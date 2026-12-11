//! `cpu` 域的报告 DTO（C10 / **D-338** 自 `application/src/cpu_service.rs` 迁出）。
//!
//! 这里只放**数据形状**：判定与取数仍住 application 的 service，本层不做
//! 计算，也不补数据——计划 §Stage 8 写明「纯渲染迁移」。
//! application 侧以 `pub use jpa_report::model::cpu::{…}` 保留既有路径。

use jpa_kernel::ExitCode;
use serde::Serialize;

/// 一条热点记录。
#[derive(Debug, Clone, Serialize)]
pub struct HotspotRow {
    /// 表内序号（1 起；`TopN` 已按口径排好序）
    pub ordinal: usize,
    /// 标签
    pub label: String,
    /// 排名口径下的取值
    pub value: f64,
    /// Self 权重
    pub self_weight: f64,
    /// Total 权重
    pub total_weight: f64,
    /// Self 样本条数
    pub self_count: u64,
    /// Total 样本条数
    pub total_count: u64,
    /// 占比文本（含分母来源）
    pub share: String,
    /// inclusive 占比文本
    pub inclusive_share: String,
    /// 跨口径占比文本
    pub cross_share: String,
    /// 身份形态；`None` = 该轴没有帧身份概念
    pub identity: Option<String>,
    /// 是否可归属（未归属线程为 false）
    pub is_attributable: Option<bool>,
    /// 合并进本行的同键数（>1 说明键发生了退化）
    pub folded_keys: u64,
    /// 栈深度（仅栈轴）
    pub depth: Option<u32>,
    /// 权重是否逐位可复现
    pub weight_is_exact: bool,
    /// 该行随附的 §9.4 注意事项原文
    pub caveat: String,
}

/// 一张 Top-N 表（四轴各一）。
#[derive(Debug, Clone, Serialize)]
pub struct AxisTable {
    /// 轴名（`THREAD` / `METHOD` / `CLASS` / `STACK`）
    pub axis: String,
    /// 轴中文标题
    pub title: String,
    /// 排名口径
    pub rank: String,
    /// 该轴的 §9.4 指标名
    pub metric: String,
    /// 分母数值
    pub denominator: f64,
    /// 分母来源标签
    pub basis: String,
    /// 候选总数（截断前）
    pub candidates: usize,
    /// 是否被 `--top` 截断
    pub truncated: bool,
    /// 该轴是否部分成功
    pub partial: bool,
    /// 表内条目
    pub entries: Vec<HotspotRow>,
    /// 该轴的吸收拒绝账面
    pub refusals: Vec<(String, String, u64)>,
    /// 逐行文本（与 `TopN::lines()` 同源，入口层不再自己拼）
    pub lines: Vec<String>,
    /// 口径披露（§8.4「占比分母显式声明」）
    pub disclosure: String,
}

/// `Self` / `Total` 两套数字的一行（WP-P4-005 的报告形态）。
#[derive(Debug, Clone, Serialize)]
pub struct FrameRow {
    /// 帧展示名
    pub frame: String,
    /// 身份档位（`ADMISSIBLE` / `NAME_ONLY` / …）
    pub identity: String,
    /// 由展示名派生的类名（无则 `None`，不冒充独立证据）
    pub derived_class: Option<String>,
    /// Self 权重
    pub self_weight: f64,
    /// Total 权重
    pub total_weight: f64,
    /// Self 样本条数
    pub self_count: u64,
    /// Total 样本条数
    pub total_count: u64,
    /// Self% 文本（含分母来源）
    pub self_share: String,
    /// Total% 文本
    pub total_share: String,
    /// 两个 §9.4 指标名（权重口径, 计数口径）
    pub metrics: [String; 2],
    /// 两条 §9.4 注意事项原文
    pub caveats: [String; 2],
    /// 权重是否逐位可复现
    pub weight_is_exact: bool,
    /// 是否为「Total < Self」的矛盾行（只能来自数据缺陷，不修数）
    pub contradictory: bool,
}

/// 树形恒等式（Self + Σ子Self == Total）的核对结果。
#[derive(Debug, Clone, Serialize)]
pub struct IdentityCheckRow {
    /// 核对节点数
    pub checked: u64,
    /// 成立数
    pub held: u64,
    /// 违反数
    pub violated: u64,
    /// 子树级违反数
    pub subtree_violated: u64,
}

/// 火焰图侧的摘要（含导出落盘结果）。
#[derive(Debug, Clone, Serialize)]
pub struct FlameSummary {
    /// 节点总数
    pub node_count: usize,
    /// 最大深度
    pub max_depth: u32,
    /// 根节点 Total
    pub root_total: f64,
    /// 吸收成功的栈数
    pub stacks_absorbed: u64,
    /// 合并掉的帧次数
    pub frames_merged: u64,
    /// 被拒栈数（口径不符 / 空栈 / 权重非法）
    pub refused_stacks: u64,
    /// 非法权重次数
    pub invalid_weights: u64,
    /// 零宽度节点数（§6.6 要求显式处理而不是丢弃）
    pub zero_weight_nodes: u64,
    /// 不完整节点数
    pub incomplete_nodes: u64,
    /// 截断栈数
    pub truncated_stacks: u64,
    /// 宽度口径（有没有可布局的宽度，§7.1）
    pub basis_kind: String,
    /// 宽度单位标签（§7.3「必须显示单位」）
    pub unit_label: String,
    /// viewport 套布局实际会绘制的矩形数
    pub drawn: usize,
    /// viewport 套布局未绘制的节点数
    pub undrawn: usize,
    /// 布局是否守恒权重（§8.6）
    pub weight_conserved: bool,
    /// 视口可见矩形数（§8.7）
    pub viewport_visible: usize,
    /// 几何自检违规（空 = 通过）
    pub geometry_violations: Vec<String>,
    /// 权重账面披露（与 app-desktop 同一判据）
    pub disclosure: Vec<(String, String)>,
    /// 写进文件的节点数（导出套不做像素聚合）
    pub exported_nodes: usize,
    /// 已写出的文件
    pub exported: Vec<String>,
}

/// 差分结论（WP-P4-009 / WP-P4-012 的 CLI 可见面）。
#[derive(Debug, Clone, Serialize)]
pub struct DiffSummary {
    /// 差分模式
    pub mode: String,
    /// 可比性四态
    pub verdict: String,
    /// 触发的差异轴
    pub differing: Vec<String>,
    /// 判定话术（domain 侧 `explain()`，不在此复写）
    pub explanation: String,
    /// 是否要求已声明的归一化分母
    pub requires_normalization: bool,
    /// 被拒绝时的原因（此时**只有结论、没有数字**，§12.3）
    pub rejected: Option<String>,
    /// 差分节点数（被拒时为 0）
    pub nodes: usize,
    /// 六态分布
    pub bands: Vec<(String, u32)>,
    /// 置信度
    pub confidence: Option<String>,
    /// §9.4 注意事项原文
    pub caveat: String,
    /// 变化幅度最大的若干行
    pub top: Vec<String>,
    /// 补充说明
    pub notes: Vec<String>,
    /// 已写出的差分 SVG
    pub exported: Vec<String>,
}

/// 一条质量发现。
#[derive(Debug, Clone, Serialize)]
pub struct QualityFindingRow {
    /// 检测类别（四维 + 顺带记录项）
    pub category: String,
    /// §16.1 维度
    pub dimension: String,
    /// 严重档位
    pub severity: String,
    /// 受影响条数（`None` = 采集器没报过，不得填 0 冒充「无影响」）
    pub affected: Option<u64>,
    /// 参与判定的总条数
    pub total: u64,
    /// 观测值原文
    pub detail: String,
}

/// 质量摘要块（`jpa cpu quality` 与分析报告共用一套字段口径）。
#[derive(Debug, Clone, Serialize)]
pub struct QualityBlock {
    /// 检测器版本
    pub detector_version: String,
    /// 四维是否全部判定完
    pub complete: bool,
    /// 最严重档位
    pub max_severity: String,
    /// 发现明细
    pub findings: Vec<QualityFindingRow>,
    /// 原始观测量（只报观测值，不打分）
    pub observations: Vec<(String, u64)>,
    /// 无法映射到 §21.2 统一模型的发现数（已登记的偏差）
    pub unmappable: usize,
    /// 落入 `domain::profile::QualitySummary` 的摘要
    pub summary: jpa_domain::profile::QualitySummary,
}

/// `jpa cpu analyze` 的产物。
#[derive(Debug, Clone, Serialize)]
pub struct CpuAnalysisReport {
    /// 数据集身份
    pub dataset_id: String,
    /// 工作区身份
    pub workspace_id: String,
    /// 生效的 Profile 类型
    pub profile_type: String,
    /// Profile 类型口径是否已确立（false = 既无调用方声明也无落库事件类型，按 `UNKNOWN` 统计）
    pub profile_type_declared: bool,
    /// 权重语义由调用方声明补齐的样本条数（导入时无从确立，分析时补声明）
    pub semantics_from_caller: usize,
    /// 涉及的 Recording（一个数据集应只有一个；多个说明有跨来源混入）
    pub recordings: Vec<String>,
    /// 读回的样本条数
    pub samples: usize,
    /// 读回的栈条数
    pub stacks: usize,
    /// 取不到栈的样本数（无引用或引用悬空）
    pub samples_without_stack: usize,
    /// 聚合器看到的条数
    pub observed: u64,
    /// 成功吸收条数
    pub absorbed: u64,
    /// 合计权重
    pub total_weight: f64,
    /// 合计样本条数
    pub total_count: u64,
    /// 权重单位
    pub weight_unit: String,
    /// 权重语义
    pub weight_semantics: String,
    /// 权重是否逐位可复现
    pub weight_is_exact: bool,
    /// 采样周期是否声明过（未声明则「原始 count 可比」这句话不能说出口）
    pub period_is_declared: bool,
    /// 分母来源
    pub denominator: String,
    /// 分母数值
    pub denominator_value: f64,
    /// Σ Self == 合计权重的自检结果
    pub weight_is_conserved: bool,
    /// 键预算降级说明（`None` = 未降级）
    pub completeness_note: Option<String>,
    /// 拒绝账面（原因 → 说明 → 条数）
    pub refusals: Vec<(String, String, u64)>,
    /// 四轴 Top-N
    pub hotspots: Vec<AxisTable>,
    /// Self/Total 明细
    pub frames: Vec<FrameRow>,
    /// 明细总行数（截断时说明还有多少）
    pub frame_rows_total: usize,
    /// 树形恒等式核对
    pub identity_check: IdentityCheckRow,
    /// 火焰图摘要与导出
    pub flame: Option<FlameSummary>,
    /// 差分结论
    pub diff: Option<DiffSummary>,
    /// 质量摘要
    pub quality: QualityBlock,
    /// 本报告引用到的 §9.4 注意事项原文（逐字转引，不二次撰写）
    pub caveats: Vec<(String, String)>,
    /// 置信度上限（Partial Result 的可见标记；`None` = 无降级）
    pub confidence_limit: Option<String>,
    /// 来源追溯
    pub provenance: Vec<String>,
}

impl CpuAnalysisReport {
    /// 结论对应的进程退出码建议。
    ///
    /// 与 `DatasetReport::exit_code()` 同一个模式：状态→退出码的映射只写一份，否则
    /// CLI 退 0 而 Desktop 报「不完整」，同一份数据得到两个结论。
    ///
    /// - 一条样本都没读回来 → `DataIncomplete`（全空的结果不是「成功但没内容」）；
    /// - 有数据但被拒 / 降级 / 键预算溢出 / 树形恒等式违反 / 有样本取不到栈 →
    ///   `PartialSuccess`；
    /// - 差分被拒出数字 → 也归部分成功：用户请求了一件当前数据做不到的事，返回 0
    ///   会让脚本以为拿到了对比结论。
    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        if self.samples == 0 || self.absorbed == 0 {
            return ExitCode::DataIncomplete;
        }
        let degraded = !self.refusals.is_empty()
            || self.completeness_note.is_some()
            || self.identity_check.violated > 0
            || self.samples_without_stack > 0
            || self.flame.as_ref().is_some_and(|flame| {
                !flame.geometry_violations.is_empty() || flame.refused_stacks > 0
            })
            || self
                .diff
                .as_ref()
                .is_some_and(|diff| diff.rejected.is_some());
        if degraded {
            return ExitCode::PartialSuccess;
        }
        ExitCode::Success
    }

    /// 人读渲染（`--json` 之外的默认输出）。
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        out.push(format!(
            "数据集 {} · Profile 类型 {} · 权重单位 {} / 语义 {}",
            self.dataset_id, self.profile_type, self.weight_unit, self.weight_semantics
        ));
        out.push(format!(
            "样本 {} 条 / 栈 {} 条 / Recording {} 个（观测 {}，吸收 {}，合计权重 {}，合计条数 {}）",
            self.samples,
            self.stacks,
            self.recordings.len(),
            self.observed,
            self.absorbed,
            trim(self.total_weight),
            self.total_count,
        ));
        out.push(format!(
            "口径：分母 {} = {} · ΣSelf==Total {} · 采样周期 {}",
            self.denominator,
            trim(self.denominator_value),
            if self.weight_is_conserved {
                "成立"
            } else {
                "不成立"
            },
            if self.period_is_declared {
                "已声明"
            } else {
                "未声明（原始 count 不比）"
            },
        ));
        if !self.profile_type_declared {
            out.push(
                "提醒：Profile 类型既无调用方声明也无落库事件类型，本报告按 UNKNOWN 口径统计。"
                    .to_string(),
            );
        }
        if self.semantics_from_caller > 0 {
            out.push(format!(
                "提醒：{} 条样本的权重口径由 --profile-type/--weight-unit 补齐（导入时 collapsed 既不含事件类型也不声明单位），不是采集器声明。",
                self.semantics_from_caller
            ));
        }
        if let Some(note) = &self.completeness_note {
            out.push(format!("提醒：{note}"));
        }
        if let Some(limit) = &self.confidence_limit {
            out.push(format!("置信度上限：{limit}"));
        }
        for (reason, explanation, count) in &self.refusals {
            out.push(format!("拒绝 {reason}（{explanation}）：{count} 条"));
        }
        out.push(String::new());
        for table in &self.hotspots {
            // 表头与口径披露由 `TopN::lines()` 自带（那里已有「轴名 + 口径 + 分母 + 候选
            // + 截断」与「口径：…」两行）：这里再拼一遍就是同一句话出现两次，用户会
            // 误以为是两张不同的表。
            out.extend(table.lines.clone());
            out.push(String::new());
        }
        out.push(format!(
            "== Self / Total 明细（前 {} 行，共 {} 行）==",
            self.frames.len(),
            self.frame_rows_total
        ));
        for row in &self.frames {
            out.push(format!(
                "{} self {} / total {}（{} 条 / {} 条）Self% {} Total% {}",
                row.frame,
                trim(row.self_weight),
                trim(row.total_weight),
                row.self_count,
                row.total_count,
                row.self_share,
                row.total_share
            ));
        }
        out.push(format!(
            "树形核对：检查 {} 节点，成立 {}，违反 {}（子树级 {}）",
            self.identity_check.checked,
            self.identity_check.held,
            self.identity_check.violated,
            self.identity_check.subtree_violated
        ));
        out.push(String::new());
        if let Some(flame) = &self.flame {
            out.push(format!(
                "== 火焰图 == 节点 {}（深度 {}，根 Total {}）· 吸收栈 {} · 合并帧 {} · 拒收 {} · 零宽节点 {} · UI 绘制 {} / 未绘制 {} · 导出 {}",
                flame.node_count,
                flame.max_depth,
                trim(flame.root_total),
                flame.stacks_absorbed,
                flame.frames_merged,
                flame.refused_stacks,
                flame.zero_weight_nodes,
                flame.drawn,
                flame.undrawn,
                flame.exported_nodes
            ));
            for (key, value) in &flame.disclosure {
                out.push(format!("  {key}: {value}"));
            }
            for violation in &flame.geometry_violations {
                out.push(format!("  几何违规：{violation}"));
            }
            for path in &flame.exported {
                out.push(format!("  已导出 {path}"));
            }
            out.push(String::new());
        }
        if let Some(diff) = &self.diff {
            out.push(format!("== 差分（{}）== {}", diff.mode, diff.explanation));
            if let Some(rejected) = &diff.rejected {
                out.push(format!("  只出结论不出数字：{rejected}"));
            } else {
                out.push(format!(
                    "  节点 {} · 置信度 {} · {}",
                    diff.nodes,
                    diff.confidence.as_deref().unwrap_or("UNKNOWN"),
                    diff.bands
                        .iter()
                        .map(|(band, count)| format!("{band}={count}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                ));
                out.push(format!("  口径提醒：{}", diff.caveat));
                for line in &diff.top {
                    out.push(format!("  {line}"));
                }
            }
            for note in &diff.notes {
                out.push(format!("  {note}"));
            }
            for path in &diff.exported {
                out.push(format!("  已导出 {path}"));
            }
            out.push(String::new());
        }
        out.push(format!(
            "== 质量 == 最严重 {} · 发现 {} 条 · 四维{}",
            self.quality.max_severity,
            self.quality.findings.len(),
            if self.quality.complete {
                "全部判定"
            } else {
                "有未判定项"
            }
        ));
        for finding in &self.quality.findings {
            out.push(format!("  {}", finding.line()));
        }
        out.push(String::new());
        out.push("口径注意事项（§9.4 原文转引）：".to_string());
        for (metric, caveat) in &self.caveats {
            out.push(format!("  {metric}: {caveat}"));
        }
        for line in &self.provenance {
            out.push(format!("追溯：{line}"));
        }
        out
    }
}

impl QualityFindingRow {
    /// 一行的话术：档位 + 类别 + 维度 + 影响面 + 观测原文。
    #[must_use]
    pub fn line(&self) -> String {
        format!(
            "[{}/{}] {} {} — {}",
            self.severity,
            self.category,
            self.dimension,
            self.affected
                .map(|count| format!("{count}/{} 条受影响", self.total))
                .unwrap_or_else(|| "影响面未记录".to_string()),
            self.detail
        )
    }
}

/// 整数值不带小数点（与 `analysis-cpu` 的展示口径一致）。
///
/// C10 / **D-338**：`CpuAnalysisReport::lines()` 的既有出数口径要用，故随 DTO 一起
/// 搬到本层；application 里剩余两处调用改为 `use jpa_report::model::cpu::trim`——
/// 一个格式化函数只允许有一处定义。
pub fn trim(value: f64) -> String {
    if !value.is_finite() {
        return "n/a".to_string();
    }
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.3}")
    }
}
