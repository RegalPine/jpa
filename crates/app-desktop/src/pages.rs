//! 12 页的页面状态与**真出口装载**（JPA-06-001 §6.1/§6.3、WP-P9-009）。
//!
//! # 这一页为什么存在
//!
//! 计划 §Stage 7 的硬要求是「每页数据接既有 service 真出口」与 **O4**「零假数据」。
//! 本文件把这两句变成结构：页面能显示的东西只有三种来源——
//!
//! 1. [`PageData`] 的输入框（用户在界面上给的字符串，原样递给 service）；
//! 2. [`Section`]（某次真出口调用的产物文本行，全部来自 `jpa-application` 的
//!    报告层或 service 报告结构，本层不补一个数、不填一个默认值）；
//! 3. [`PageData::note`]（空态与失败：写明「为什么这一页现在什么都没有」）。
//!
//! 没有第四种。写死的示例数字会让「界面伪装能力」重新出现，而 P1 用占位标注正是
//! 为了不让它出现——翻成 12 页全 Live 之后，同一条纪律换了实现形态。
//!
//! # 与 CLI / Skill 的口径关系（三入口一致性的地基）
//!
//! 报告文本一律由 `jpa_application::report::*` 渲染，页面不做二次排版；
//! `DetectOptions` / `AnalyzeOptions` 的构造逐字段对齐
//! `crates/agent-core/src/skills.rs` 里 anomaly-detection / root-cause 两个 Skill
//! 的构造（空域表 = 八域全跑、空绑定 = 信号槽全部计未接线、指纹三项 `None`、
//! `pid = 0`、`persist = true`）。入口之间唯一的差别是**取值来自输入框**而不是
//! 命令行参数或 `arguments` 表，所以同一条用例在三个入口得到同一份语义结论。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use jpa_agent_core::runtime::SkillRuntime;
use jpa_agent_skill::invocation::{InvocationContext, InvocationOutcome, SkillRequest};
use jpa_application::{
    AnalysisReport, AnalyzeOptions, ApplicationService, BaselineBoard, ComparableState,
    CpuAnalysisReport, CpuAnalyzeOptions, CpuService, DatasetRow, DetectOptions, DetectReport,
    DiagnoseOptions, DiagnoseReport, DiagnosisService, DiagnosticOperation, DiagnosticService,
    DiffMode, EntityRef, GcAnalysisReport, GcAnalyzeOptions, GcService, GraphFacts,
    JvmInventoryReport, JvmTargetRow, LockAnalysisReport, LockAnalyzeOptions, LockService,
    MemoryAnalysisReport, MemoryAnalyzeOptions, MemoryService, MonitorSampleReport,
    MonitorSeriesReport, MonitorService, MonitorSource, MonitorWatchReport, ProfileQualityReport,
    SymptomClass, ThreadAnalysisReport, ThreadAnalyzeOptions, ThreadService, TraceAnalysisReport,
    TraceAnalyzeOptions, TraceService,
};
// P9 Stage 8 / C10（入口文档 **D-338**）：11 份渲染器已从 application 拆到 jpa-report，
// 本入口直接从渲染层取文本出口——「CLI 与 Desktop 共用同一份渲染函数」这条保证
// 只剩一个真出处可讲，走 application 的兼容 re-export 会让拆分失去可验证性。
use jpa_report::{
    AnomalyReport, CpuReport, DiagnosticReport, GcReport, LockReport, MemoryReport, MonitorReport,
    ReportFormat, RootCauseReport, ThreadReport, TraceReport,
};
// 火焰图口径的两个取值类型：与 CLI `--profile-type` / `--weight-unit` 同一类型，
// 解析也同一个函数（见 `PageData::cpu_options`），入口层不建第二张表。
use jpa_domain::profile::{ProfileType, WeightUnit};
use jpa_kernel::{DatasetId, JpaError};
use jpa_visualization::compare::{
    build_comparison, Assessment, ComparisonInput, ComparisonOutcome, HypothesisComparisonTable,
    HypothesisInput, VerificationCost,
};
use jpa_visualization::evidence::{DiagnosisGraphInput, EvidenceGraph, EvidenceNodeKind};
use jpa_visualization::flame::FlameGraphDataset;

use crate::app::DesktopApp;
use crate::flame::FlameView;
use crate::nav::View;

/// 区块标题：`JVM 实例` 之类的锚点名。
pub mod anchor {
    /// 数据集清单
    pub const DATASETS: &str = "数据集清单";
    /// JVM 实例
    pub const JVM_TARGETS: &str = "JVM 实例";
    /// 环境拓扑（C2 里 `Topology` 的降级落点）
    pub const TOPOLOGY: &str = "环境拓扑";
    /// 能力档案
    pub const CAPABILITIES: &str = "能力档案";
    /// 实例描述
    pub const DESCRIBE: &str = "实例描述";
    /// 采样快照
    pub const SAMPLE: &str = "采样快照";
    /// 连续观察
    pub const WATCH: &str = "连续观察";
    /// 指标趋势
    pub const SERIES: &str = "指标趋势";
    /// CPU Profile
    pub const CPU: &str = "CPU Profile";
    /// Profile 质量
    pub const CPU_QUALITY: &str = "Profile 质量";
    /// 火焰图
    pub const FLAME: &str = "火焰图";
    /// GC 分析
    pub const GC: &str = "GC 分析";
    /// Heap 分析
    pub const MEMORY: &str = "Heap 分析";
    /// 线程分析
    pub const THREADS: &str = "线程分析";
    /// 锁竞争
    pub const LOCKS: &str = "锁竞争";
    /// 调用链分析
    pub const TRACES: &str = "调用链分析";
    /// 八要素闸门
    pub const GATE: &str = "八要素闸门";
    /// 异常检测
    pub const DETECT: &str = "异常检测";
    /// 根因调查
    pub const ROOT_CAUSE: &str = "根因调查";
    /// 基线看板
    pub const BASELINES: &str = "基线看板";
    /// 证据图
    pub const EVIDENCE: &str = "证据图";
    /// 假设比较表
    pub const COMPARISON: &str = "假设比较表";
    /// 报告渲染
    pub const REPORTS: &str = "报告渲染";
    /// Skill 清单
    pub const SKILLS: &str = "Skill 清单";
    /// Skill 调用（一次 run 的结果面）
    pub const SKILL_RUN: &str = "Skill 调用";
    /// 工具调用轨迹
    pub const TRAILS: &str = "工具调用轨迹";
    /// 待授权凭证
    pub const GRANTS: &str = "待授权凭证";
    /// 审计链
    pub const AUDIT: &str = "审计链";
}

/// 报告层文本按行拆开（界面与离屏测试共用同一份行序）。
fn to_lines(text: String) -> Vec<String> {
    text.lines().map(str::to_string).collect()
}

/// 结构体的 JSON 文本（用于「字段太多且都在下游」的档案类报告）。
///
/// 为什么手搓行不如直接序列化：这些结构全部 `derive(Serialize)`，序列化出的就是
/// 下游算出来的字段本身；在入口逐字段拼串等于给同一份数据建第二个视图，
/// 少拼一个字段界面不会报错，只会少说话。
fn json_lines<T: serde::Serialize>(value: &T) -> Vec<String> {
    serde_json::to_string_pretty(value)
        .map(to_lines)
        .unwrap_or_else(|error| vec![format!("序列化失败：{error}")])
}

/// 一个展示区块：标题 + 真出口产出的文本行。
#[derive(Debug, Clone)]
pub struct Section {
    /// 区块标题（同时是 `tests/offscreen.rs` 的断言锚点）
    pub title: &'static str,
    /// 文本行
    pub lines: Vec<String>,
}

impl Section {
    /// 由文本行构造。
    pub fn new(title: &'static str, lines: Vec<String>) -> Self {
        Self { title, lines }
    }

    /// 由报告层渲染结果构造。
    pub fn from_render(title: &'static str, rendered: String) -> Self {
        Self::new(title, to_lines(rendered))
    }
}

/// 已装载的分析产物（Reports 页据此再渲染，不另算一套）。
#[derive(Default)]
pub struct Artifacts {
    /// `CpuService::analyze`
    pub cpu: Option<CpuAnalysisReport>,
    /// `CpuService::quality`
    pub cpu_quality: Option<ProfileQualityReport>,
    /// `MemoryService::analyze`
    pub memory: Option<MemoryAnalysisReport>,
    /// `GcService::analyze_gc_log_file`
    pub gc: Option<GcAnalysisReport>,
    /// `ThreadService::analyze`
    pub thread: Option<ThreadAnalysisReport>,
    /// `LockService::analyze`
    pub lock: Option<LockAnalysisReport>,
    /// `TraceService::analyze`
    pub trace: Option<TraceAnalysisReport>,
    /// `MonitorService::monitor_sample`
    pub sample: Option<MonitorSampleReport>,
    /// `MonitorService::monitor_watch`
    pub watch: Option<MonitorWatchReport>,
    /// `MonitorService::monitor_series`
    pub series: Option<MonitorSeriesReport>,
    /// `MonitorService::jvm_list`
    pub inventory: Option<JvmInventoryReport>,
    /// `DiagnosticService::diagnose`
    pub diagnose: Option<DiagnoseReport>,
    /// `DiagnosisService::detect`
    pub detect: Option<DetectReport>,
    /// `DiagnosisService::analyze`
    pub analysis: Option<AnalysisReport>,
    /// `DiagnosisService::baseline_board`
    pub baselines: Option<BaselineBoard>,
    /// `DiagnosisService::graph_facts`（实体面，供图模型与比较表）
    pub facts: Option<GraphFacts>,
}

impl Artifacts {
    /// 已装载的产物域数。
    #[must_use]
    pub fn loaded(&self) -> usize {
        [
            self.cpu.is_some(),
            self.cpu_quality.is_some(),
            self.memory.is_some(),
            self.gc.is_some(),
            self.thread.is_some(),
            self.lock.is_some(),
            self.trace.is_some(),
            self.sample.is_some(),
            self.watch.is_some(),
            self.series.is_some(),
            self.inventory.is_some(),
            self.diagnose.is_some(),
            self.detect.is_some(),
            self.analysis.is_some(),
            self.baselines.is_some(),
            self.facts.is_some(),
        ]
        .into_iter()
        .filter(|loaded| *loaded)
        .count()
    }
}

/// 10 个新页共用的输入与装载结果。
///
/// 输入字段全是**字符串**：入口不做猜测式修正（空串就当缺参如实说），否则
/// 「界面填了什么」与「service 收到什么」之间隔了一次静默转换。
#[derive(Default)]
pub struct PageData {
    /// 数据集身份（Profiling / Investigations 的取数边界）
    pub dataset_id: String,
    /// 差分基线数据集
    pub baseline_id: String,
    /// 主文件路径（HPROF / GC 日志 / Thread Dump / OTLP / 回放夹具）
    pub file_path: String,
    /// 第二份快照路径
    pub second_file: String,
    /// 目标 PID
    pub pid: String,
    /// 诊断会话身份
    pub session_id: String,
    /// 目标实体类型标签
    pub target_type: String,
    /// 目标实体 ID
    pub target_id: String,
    /// 问题陈述
    pub problem: String,
    /// 症状分类标签（空 = 由问题陈述反查）
    pub symptom: String,
    /// 目标作用域标签
    pub scope: String,
    /// 窗口起点（epoch 毫秒）
    pub window_from: String,
    /// 窗口终点
    pub window_to: String,
    /// 可比性：`direct` / `mapped` / `because:<原因>`
    pub comparability: String,
    /// 报告格式（`json` / `markdown`）
    pub report_format: String,
    /// Top-N
    pub top: String,
    /// 采样轮次
    pub rounds: String,
    /// 轮间隔毫秒
    pub interval_ms: String,
    /// 诊断操作标签
    pub operation: String,
    /// `--profile-type` 的界内对应物（空 = 不声明，与 CLI 不给该 flag 同语义）
    pub profile_type: String,
    /// `--weight-unit` 的界内对应物（collapsed 不声明单位，不声明就只能出不来宽度图）
    pub weight_unit: String,
    /// 生产档收紧
    pub production: bool,
    /// Skill ID
    pub skill_id: String,
    /// Skill 参数（`k=v` 空格分隔）
    pub skill_args: String,
    /// 已装载区块（键 = 页面标签）
    sections: BTreeMap<&'static str, Vec<Section>>,
    /// 空态与失败披露（键 = 页面标签）
    notes: BTreeMap<&'static str, String>,
    /// 分析产物
    pub artifacts: Artifacts,
    /// 火焰图 widget 状态
    pub flame: FlameView,
    /// 火焰图数据集（Profiling 页装载，widget 每帧从它取快照）
    pub flame_dataset: Option<Arc<FlameGraphDataset>>,
    /// 数据集清单
    pub datasets: Vec<DatasetRow>,
    /// Skill 运行时
    pub runtime: Option<SkillRuntime>,
    /// 最近一次 Skill 调用结果
    pub outcome: Option<InvocationOutcome>,
}

impl PageData {
    /// 新页面状态：缺省值全部取 CLI 的同一档（`markdown` / `direct` / `DEFAULT_TOP`）。
    #[must_use]
    pub fn fresh() -> Self {
        Self {
            report_format: "markdown".to_string(),
            // 可比性**不预填**：CLI 的 `--comparability` 与 Skill 的 `comparability`
            // 参数缺了都是直接报错（“必须交代可比性”），入口预上 `direct`
            // 等于替用户声明两个数据集的时钟可直接对齐，三入口就不一致了。
            top: jpa_application::DEFAULT_TOP.to_string(),
            rounds: "2".to_string(),
            interval_ms: "0".to_string(),
            operation: DiagnosticOperation::ALL[0].label().to_string(),
            flame: FlameView::new(),
            ..Self::default()
        }
    }

    /// 写入一个区块（同标题覆盖，反复点同一按钮不会把列表堆长）。
    pub fn put(&mut self, view: View, section: Section) {
        let bucket = self.sections.entry(view.label()).or_default();
        match bucket.iter_mut().find(|item| item.title == section.title) {
            Some(existing) => *existing = section,
            None => bucket.push(section),
        }
    }

    /// 某页已装载的区块。
    #[must_use]
    pub fn sections(&self, view: View) -> &[Section] {
        self.sections
            .get(view.label())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// 清空某页区块与披露。
    pub fn clear(&mut self, view: View) {
        self.sections.remove(view.label());
        self.notes.remove(view.label());
    }

    /// 登记空态/失败披露。
    pub fn note(&mut self, view: View, text: impl Into<String>) {
        self.notes.insert(view.label(), text.into());
    }

    /// 取某页的披露文本。
    #[must_use]
    pub fn note_of(&self, view: View) -> Option<&str> {
        self.notes.get(view.label()).map(String::as_str)
    }

    /// 选定格式。
    #[must_use]
    pub fn format(&self) -> ReportFormat {
        ReportFormat::parse(&self.report_format).unwrap_or(ReportFormat::Markdown)
    }

    /// 格式串是否被接受（用于把「写了个不认识的格式」这件事披露出来）。
    #[must_use]
    pub fn format_is_valid(&self) -> bool {
        ReportFormat::parse(&self.report_format).is_some()
    }

    /// 数据集身份。
    fn dataset(&self, view: View) -> Result<DatasetId, JpaError> {
        let raw = self.dataset_id.trim();
        if raw.is_empty() {
            return Err(missing(view, "数据集 ID"));
        }
        DatasetId::parse(raw)
    }

    /// 基线数据集身份（空串 = 不做差分，不是缺参）。
    fn baseline(&self, view: View) -> Result<Option<DatasetId>, JpaError> {
        let raw = self.baseline_id.trim();
        if raw.is_empty() {
            return Ok(None);
        }
        // 非法身份不静默退回「无基线」：那是把用户的差分意图抹掉，必须带着页名拒。
        DatasetId::parse(raw).map(Some).map_err(|error| {
            error
                .with_operation(format!("desktop.{}.baseline", view.label()))
                .with_module("jpa-app-desktop")
        })
    }

    /// 主文件路径。
    fn path(&self, view: View) -> Result<PathBuf, JpaError> {
        let raw = self.file_path.trim();
        if raw.is_empty() {
            return Err(missing(view, "文件路径"));
        }
        Ok(PathBuf::from(raw))
    }

    /// 第二份快照（空串 = 未给，不是「给一个空路径」）。
    fn second_path(&self) -> Option<PathBuf> {
        let raw = self.second_file.trim();
        (!raw.is_empty()).then(|| PathBuf::from(raw))
    }

    /// PID。
    fn pid_value(&self, view: View) -> Result<u32, JpaError> {
        let raw = self.pid.trim();
        if raw.is_empty() {
            return Err(missing(view, "PID"));
        }
        raw.parse::<u32>().map_err(|_| {
            JpaError::invalid_input(format!("PID 必须是十进制正整数，收到: {raw}"))
                .with_operation("desktop.input.pid")
                .with_module("jpa-app-desktop")
        })
    }

    /// 会话身份。
    fn session(&self, view: View) -> Result<String, JpaError> {
        let raw = self.session_id.trim();
        if raw.is_empty() {
            return Err(missing(view, "诊断会话 ID"));
        }
        Ok(raw.to_string())
    }

    /// 整数输入（空/非法都如实报错，不退回默认值）。
    fn number(&self, raw: &str, field: &str) -> Result<i64, JpaError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(JpaError::invalid_input(format!("{field} 不能为空"))
                .with_operation("desktop.input.number")
                .with_module("jpa-app-desktop"));
        }
        trimmed.parse::<i64>().map_err(|_| {
            JpaError::invalid_input(format!("{field} 必须是整数，收到: {trimmed}"))
                .with_operation("desktop.input.number")
                .with_module("jpa-app-desktop")
        })
    }

    /// Top-N。
    #[must_use]
    pub fn top_n(&self) -> usize {
        self.top
            .trim()
            .parse::<usize>()
            .unwrap_or(jpa_application::DEFAULT_TOP)
            .max(1)
    }

    /// 采样轮次。
    #[must_use]
    pub fn rounds_n(&self) -> usize {
        self.rounds.trim().parse::<usize>().unwrap_or(1).max(1)
    }

    /// 轮间隔毫秒（`0` = 用 `JmxConfig` 默认间隔，语义见 `MonitorOptions`）。
    #[must_use]
    pub fn interval_n(&self) -> u64 {
        self.interval_ms.trim().parse::<u64>().unwrap_or(0)
    }

    /// 窗口两端。
    fn window(&self, view: View) -> Result<(i64, i64), JpaError> {
        let from = self.number(&self.window_from, "窗口起点(ms)")?;
        let to = self.number(&self.window_to, "窗口终点(ms)")?;
        if from > to {
            return Err(JpaError::invalid_input(format!(
                "{} 的窗口反向：起点 {from} > 终点 {to}",
                view.label()
            ))
            .with_operation("desktop.input.window")
            .with_module("jpa-app-desktop"));
        }
        Ok((from, to))
    }

    /// 目标实体引用（词表单点在 application，入口不建第二张表）。
    fn entity(&self, view: View) -> Result<EntityRef, JpaError> {
        let kind = jpa_application::parse_entity_type("target_type", self.target_type.trim())
            .map_err(|_| missing(view, "目标实体类型"))?;
        let raw = self.target_id.trim();
        if raw.is_empty() {
            return Err(missing(view, "目标 ID"));
        }
        EntityRef::new(kind, raw.to_string()).ok_or_else(|| {
            JpaError::invalid_input(format!("目标 ID 非法: {raw}"))
                .with_operation("desktop.input.target")
                .with_module("jpa-app-desktop")
        })
    }

    /// 可比性声明（**R-80** 硬门输入）：必须显式说，不由本层替选原因。
    fn comparable(&self, view: View) -> Result<ComparableState, JpaError> {
        let text = self.comparability.trim().to_string();
        if text.is_empty() {
            return Err(missing(view, "可比性声明"));
        }
        if let Some(reason) = text.strip_prefix("because:") {
            return jpa_application::parse_indeterminate_reason("comparability", reason)
                .map(ComparableState::Indeterminate);
        }
        jpa_application::parse_comparability("comparability", &text).map_err(|_| {
            JpaError::invalid_input(format!(
                "可比性只能是 direct / mapped / because:<原因>，收到: {text}"
            ))
            .with_operation("desktop.input.comparability")
            .with_module("jpa-app-desktop")
        })
    }

    /// 症状分类（空 = 交给 service 从问题陈述反查，反查不到它会拒并说明）。
    fn symptom(&self) -> Option<SymptomClass> {
        let raw = self.symptom.trim();
        if raw.is_empty() {
            return None;
        }
        jpa_application::parse_symptom_class("symptom", raw).ok()
    }

    /// 口径声明（**与 CLI `--profile-type` 同一张表**：`parse_profile_type` 是唯一入口）。
    /// 非法取值如实报错，不退回「未声明」——那会让用户以为声明生效了。
    fn declared_profile_type(&self, view: View) -> Result<Option<ProfileType>, JpaError> {
        let raw = self.profile_type.trim();
        if raw.is_empty() {
            return Ok(None);
        }
        jpa_application::parse_profile_type(raw)
            .map(Some)
            .ok_or_else(|| invalid_text(view, "Profile 类型", raw, "cpu|wall|alloc|lock"))
    }

    /// 权重单位声明（同上，查表在 data-access 那一份）。
    fn declared_weight_unit(&self, view: View) -> Result<Option<WeightUnit>, JpaError> {
        let raw = self.weight_unit.trim();
        if raw.is_empty() {
            return Ok(None);
        }
        jpa_application::parse_weight_unit(raw)
            .map(Some)
            .ok_or_else(|| invalid_text(view, "权重单位", raw, "samples|nanos|millis|micros|bytes"))
    }

    /// CPU 侧三个出口共用的选项构造（口径只在这里拼一次）。
    fn cpu_options(&self, view: View) -> Result<CpuAnalyzeOptions, JpaError> {
        let baseline = self.baseline(view)?;
        Ok(CpuAnalyzeOptions {
            top: self.top_n(),
            diff: baseline.map(|_| DiffMode::Baseline),
            baseline,
            canvas_width_px: jpa_application::DEFAULT_CANVAS_WIDTH_PX,
            profile_type: self.declared_profile_type(view)?,
            weight_unit: self.declared_weight_unit(view)?,
            ..CpuAnalyzeOptions::default()
        })
    }

    /// `k=v` 形式的 Skill 参数表。
    fn arguments(&self) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for pair in self.skill_args.split_whitespace() {
            if let Some((key, value)) = pair.split_once('=') {
                map.insert(key.to_string(), value.to_string());
            }
        }
        map
    }
}

/// 缺参的统一说法（每个页面都要能回答「为什么这一页没动」）。
fn missing(view: View, field: &str) -> JpaError {
    JpaError::invalid_input(format!("{} 页缺少输入：{field}", view.label()))
        .with_operation("desktop.input")
        .with_module("jpa-app-desktop")
}

/// 取值不在词表里的统一说法（合法值列出来，否则用户只能猜）。
fn invalid_text(view: View, field: &str, got: &str, legal: &str) -> JpaError {
    JpaError::invalid_input(format!(
        "{} 页的{field}取值不在词表里（可用 {legal}），收到: {got}",
        view.label()
    ))
    .with_operation("desktop.input")
    .with_module("jpa-app-desktop")
}

// ---------------------------------------------------------------------------
// 装载动作：每个方法对应一次（或一组）真出口调用
// ---------------------------------------------------------------------------

impl DesktopApp {
    /// 记录一次真出口失败：如实写进页面披露与状态栏。
    pub(crate) fn record(&mut self, view: View, error: JpaError) {
        let note = format!("{} 装载失败：{}", view.label(), error.summary());
        self.status_line = note.clone();
        self.page.note(view, note);
    }

    /// 取服务并把失败写进页面（10 页装载的统一前置）。
    fn service_for(&mut self, view: View) -> Option<Arc<ApplicationService>> {
        match self.service() {
            Ok(service) => Some(service),
            Err(error) => {
                self.record(view, error);
                None
            }
        }
    }

    /// Overview：数据集清单（与 `jpa data list` 同一个出口、同一份判定）。
    pub fn load_datasets(&mut self) {
        let view = View::Overview;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let rows = match service.list_datasets() {
            Ok(rows) => rows,
            Err(error) => return self.record(view, error),
        };
        let total = rows.len();
        let usable = rows.iter().filter(|row| row.usable()).count();
        let mut lines = vec![format!(
            "在册数据集 {total} 个，可分析 {usable} 个（可用性判定取 DatasetRow::usable，与 jpa data list 同一条）"
        )];
        for row in &rows {
            lines.push(format!(
                "{} type={} state={} quality={} records={} size={} v{} sources={}",
                row.dataset_id,
                row.type_label,
                row.state_label,
                row.quality_label,
                row.record_count,
                row.size_bytes,
                row.dataset_version,
                row.source_count
            ));
            if let Some(reason) = row.refusal() {
                lines.push(format!("  └ 不可用于分析：{reason}"));
            }
        }
        if total == 0 {
            lines.push(
                "库里没有任何已登记数据集：先跑 jpa data import 或本页的导入路径".to_string(),
            );
        }
        self.page.datasets = rows;
        self.page.put(view, Section::new(anchor::DATASETS, lines));
    }

    /// JVM 页：枚举 + 环境拓扑区块（C2 里 `Topology` 的降级落点）。
    pub fn load_jvm_inventory(&mut self) {
        let view = View::Jvm;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let Ok(monitor) = MonitorService::from_service(&service) else {
            return;
        };
        match monitor.jvm_list(None) {
            Ok(report) => {
                self.page.put(
                    view,
                    Section::new(anchor::JVM_TARGETS, inventory_lines(&report)),
                );
                self.page
                    .put(view, Section::new(anchor::TOPOLOGY, source_lines(&report)));
                self.page.artifacts.inventory = Some(report);
                self.page
                    .note(view, "枚举已跑完（ps / jcmd -l / /proc 三臂）");
            }
            Err(error) => self.record(view, error),
        }
    }

    /// JVM 页：能力档案。
    pub fn load_jvm_capabilities(&mut self) {
        let view = View::Jvm;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let pid = match self.page.pid_value(view) {
            Ok(pid) => pid,
            Err(error) => return self.record(view, error),
        };
        let Ok(monitor) = MonitorService::from_service(&service) else {
            return;
        };
        match monitor.jvm_capabilities(pid, None) {
            Ok(report) => {
                let mut lines = vec![
                    format!(
                        "PID {} 的能力档案：jcmd 未提供 ⇒ 依赖 Attach 的项记未探测；缺记录项 {} 个；退出码 {}",
                        report.pid,
                        report.missing.len(),
                        report.exit_code.as_i32()
                    ),
                    format!("档案条目 {} 项", report.profile.entries.len()),
                ];
                lines.extend(report.disclaimers.clone());
                lines.extend(json_lines(&report.profile.entries));
                self.page
                    .put(view, Section::new(anchor::CAPABILITIES, lines));
            }
            Err(error) => self.record(view, error),
        }
    }

    /// JVM 页：单实例描述。
    pub fn load_jvm_describe(&mut self) {
        let view = View::Jvm;
        let service = match self.service() {
            Ok(service) => service,
            Err(error) => return self.record(view, error),
        };
        let Ok(monitor) = MonitorService::from_service(&service) else {
            return;
        };
        let pid = match self.page.pid_value(view) {
            Ok(pid) => pid,
            Err(error) => return self.record(view, error),
        };
        match monitor.jvm_describe(pid) {
            Ok(report) => {
                let mut lines = vec![
                    format!(
                        "PID {} 枚举命中 {}；退出码 {}",
                        report.pid,
                        if report.found { "是" } else { "否" },
                        report.exit_code.as_i32()
                    ),
                    "未命中判 TARGET_NOT_FOUND，不给静默空档案".to_string(),
                ];
                lines.extend(report.disclaimers.clone());
                if let Some(target) = &report.target {
                    lines.push(target_line(target));
                }
                for divergence in &report.divergences {
                    lines.push(format!(
                        "分歧 pid={} {} source={} {}",
                        divergence.pid, divergence.kind, divergence.source, divergence.detail
                    ));
                }
                self.page.put(view, Section::new(anchor::DESCRIBE, lines));
            }
            Err(error) => self.record(view, error),
        }
    }

    /// Monitoring 页：一次采样（文件框给了路径就走录制回放臂，否则走真进程桥）。
    pub fn load_monitor_sample(&mut self) {
        let view = View::Monitoring;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let (source, note) = match self.monitor_source(view) {
            Ok(pair) => pair,
            Err(error) => return self.record(view, error),
        };
        let Ok(monitor) = MonitorService::from_service(&service) else {
            return;
        };
        let pid = match self.page.pid_value(view) {
            Ok(pid) => pid,
            Err(error) => return self.record(view, error),
        };
        match monitor.monitor_sample(&source, pid) {
            Ok(report) => {
                let section = Section::from_render(
                    anchor::SAMPLE,
                    MonitorReport::sample(&report).render(self.page.format()),
                );
                self.page.note(view, note);
                self.page.artifacts.sample = Some(report);
                self.page.put(view, section);
            }
            Err(error) => self.record(view, error),
        }
    }

    /// Monitoring 页：连续观察（只出汇总，不出点）。
    pub fn load_monitor_watch(&mut self) {
        let view = View::Monitoring;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let Ok(monitor) = MonitorService::from_service(&service) else {
            return;
        };
        let (source, _) = match self.monitor_source(view) {
            Ok(pair) => pair,
            Err(error) => return self.record(view, error),
        };
        let pid = match self.page.pid_value(view) {
            Ok(pid) => pid,
            Err(error) => return self.record(view, error),
        };
        let (rounds, interval) = (self.page.rounds_n(), self.page.interval_n());
        match monitor.monitor_watch(&source, pid, rounds, interval, None) {
            Ok(report) => {
                let section = Section::from_render(
                    anchor::WATCH,
                    MonitorReport::watch(&report).render(self.page.format()),
                );
                self.page.artifacts.watch = Some(report);
                self.page.put(view, section);
            }
            Err(error) => self.record(view, error),
        }
    }

    /// Monitoring 页：趋势序列（曲线表 + 汇总，同一份采样产物）。
    pub fn load_monitor_series(&mut self) {
        let view = View::Monitoring;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let Ok(monitor) = MonitorService::from_service(&service) else {
            return;
        };
        let (source, _) = match self.monitor_source(view) {
            Ok(pair) => pair,
            Err(error) => return self.record(view, error),
        };
        let pid = match self.page.pid_value(view) {
            Ok(pid) => pid,
            Err(error) => return self.record(view, error),
        };
        let (rounds, interval) = (self.page.rounds_n(), self.page.interval_n());
        match monitor.monitor_series(&source, pid, rounds, interval, None) {
            Ok(report) => {
                let curves = report.series.len();
                let points: usize = report.series.iter().map(|row| row.samples.len()).sum();
                // 汇总行放块首而不是块尾：`Section` 的上屏行有 `MAX_RENDERED_LINES`
                // 上限（R-86），曲线/点数这种结论行若排在 124 行表格之后，
                // 就永远进不了视口——数据在，但界面上看不到等于没有。
                let mut lines = vec![format!(
                    "曲线 {curves} 条 / 采样点 {points} 个（未聚合成图的部分保留在报告层文本里）"
                )];
                lines.extend(to_lines(
                    MonitorReport::series(&report).render(self.page.format()),
                ));
                self.page.artifacts.series = Some(report);
                self.page.put(view, Section::new(anchor::SERIES, lines));
            }
            Err(error) => self.record(view, error),
        }
    }

    /// 采样来源选臂：给了文件路径 = 录制回放；没给 = 真进程桥（两者都是真出口）。
    fn monitor_source(&self, view: View) -> Result<(MonitorSource, String), JpaError> {
        if self.file_source_present() {
            let path = self.page.path(view)?;
            Ok((
                MonitorSource::Replay(path.clone()),
                format!("采样来源：录制回放 {}", path.display()),
            ))
        } else {
            Ok((
                MonitorSource::Live,
                "采样来源：真进程桥（JPA_JAVA_HOME / JPA_BRIDGE_CLASSES 任一缺失即报 Err，不静默起半个进程）".to_string(),
            ))
        }
    }

    /// 文件框是否被用于「回放夹具」而不是「待分析文件」。
    fn file_source_present(&self) -> bool {
        !self.page.file_path.trim().is_empty()
    }

    /// Profiling 页：CPU 分析 + 差分（§6.2 Performance 子树的 CPU / Methods）。
    pub fn load_cpu(&mut self) {
        let view = View::Profiling;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let Ok(cpu) = CpuService::from_service(&service) else {
            return;
        };
        let dataset_id = match self.page.dataset(view) {
            Ok(id) => id,
            Err(error) => return self.record(view, error),
        };
        let options = match self.page.cpu_options(view) {
            Ok(options) => options,
            // 口径声明非法时必须停下：把「cpu」写成「CPUx」却静默按未声明处理，
            // 界面就会显示出一份用户以为没要的分析。
            Err(error) => return self.record(view, error),
        };
        match cpu.analyze(dataset_id, &options) {
            Ok(report) => {
                let format = self.page.format();
                let section =
                    Section::from_render(anchor::CPU, CpuReport::new(&report).render(format));
                self.page.artifacts.cpu = Some(report);
                self.page.put(view, section);
            }
            Err(error) => self.record(view, error),
        }
    }

    /// Profiling 页：Profile 质量四维（与 CLI `jpa cpu quality` 同一个出口）。
    pub fn load_cpu_quality(&mut self) {
        let view = View::Profiling;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let Ok(cpu) = CpuService::from_service(&service) else {
            return;
        };
        let dataset_id = match self.page.dataset(view) {
            Ok(id) => id,
            Err(error) => return self.record(view, error),
        };
        match cpu.quality(dataset_id) {
            Ok(report) => {
                let lines = report.lines();
                self.page.artifacts.cpu_quality = Some(report);
                self.page
                    .put(view, Section::new(anchor::CPU_QUALITY, lines));
            }
            Err(error) => self.record(view, error),
        }
    }

    /// Profiling 页：装载火焰图（复用 `jpa-visualization` 的建树产物 + 本 crate widget）。
    pub fn load_flame(&mut self) {
        let view = View::Profiling;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let Ok(cpu) = CpuService::from_service(&service) else {
            return;
        };
        let dataset_id = match self.page.dataset(view) {
            Ok(id) => id,
            Err(error) => return self.record(view, error),
        };
        // 口径与 Top/基线一样只从 `cpu_options` 拼：collapsed 样本的权重单位是
        // Unknown，不声明 `profile_type` 时 `build_flame` 算不出布局（返回失败），
        // 这与 CLI 必须传 `--profile-type` 是同一条纪律（见 app-cli 火焰图用例）。
        let options = match self.page.cpu_options(view) {
            Ok(options) => options,
            Err(error) => return self.record(view, error),
        };
        match cpu.flame_dataset(dataset_id, &options) {
            Ok(dataset) => {
                let nodes = dataset.tree.node_count();
                let width = (self.content_width() - 24.0).max(320.0);
                self.page.flame_dataset = Some(Arc::clone(&dataset));
                self.page.flame.spawn(dataset, width);
                self.page.put(
                    view,
                    Section::new(
                        anchor::FLAME,
                        vec![
                            format!("火焰图已装载：节点 {nodes} 个，画布宽 {:.0} px", width),
                            "布局与配色由 jpa-visualization 算好，本入口只画矩形（零口径重算）"
                                .to_string(),
                        ],
                    ),
                );
            }
            Err(error) => self.record(view, error),
        }
    }

    /// Profiling 页：GC 日志分析（§6.2 Performance 子树含 GC，故归本页）。
    pub fn load_gc(&mut self) {
        let view = View::Profiling;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let Ok(gc) = GcService::from_service(&service) else {
            return;
        };
        let path = match self.page.path(view) {
            Ok(path) => path,
            Err(error) => return self.record(view, error),
        };
        let options = GcAnalyzeOptions::default();
        match gc.analyze_gc_log_file(&path, &options) {
            Ok(report) => {
                let format = self.page.format();
                let section =
                    Section::from_render(anchor::GC, GcReport::new(&report).render(format));
                self.page.artifacts.gc = Some(report);
                self.page.put(view, section);
            }
            Err(error) => self.record(view, error),
        }
    }

    /// Memory 页：HPROF 分析（Heap / 对象图 / 引用链）。
    pub fn load_memory(&mut self) {
        let view = View::Memory;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let Ok(memory) = MemoryService::from_service(&service) else {
            return;
        };
        let file = match self.page.path(view) {
            Ok(file) => file,
            Err(error) => return self.record(view, error),
        };
        let options = MemoryAnalyzeOptions {
            file,
            top: self.page.top_n(),
            // 桌面端不开放单例规则旋钮（与下方 Threads 页的池命名模式旋钮同一纪律）：
            // 用户补充规则只走 CLI `--extra-singleton-rule` 与配置文件
            // `analysis.singleton_rules` 两个入口，本层靠 `..default()` 保持空，
            // 内置表的对照与覆盖面披露照旧产出。
            ..MemoryAnalyzeOptions::default()
        };
        match memory.analyze(&options) {
            Ok(report) => {
                let format = self.page.format();
                let section =
                    Section::from_render(anchor::MEMORY, MemoryReport::new(&report).render(format));
                self.page.artifacts.memory = Some(report);
                self.page.put(view, section);
            }
            Err(error) => self.record(view, error),
        }
    }

    /// Threads 页：线程 / 线程池 / 死锁。
    pub fn load_threads(&mut self) {
        let view = View::Threads;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let Ok(thread) = ThreadService::from_service(&service) else {
            return;
        };
        let file = match self.page.path(view) {
            Ok(file) => file,
            Err(error) => return self.record(view, error),
        };
        let options = ThreadAnalyzeOptions {
            file,
            second_file: self.page.second_path(),
            // 桌面端暂不开放池命名模式旋钮（CLI `--extra-pool-prefix` 专属）
            extra_pool_prefix: Vec::new(),
        };
        match thread.analyze(&options) {
            Ok(report) => {
                let format = self.page.format();
                let section = Section::from_render(
                    anchor::THREADS,
                    ThreadReport::new(&report).render(format),
                );
                self.page.artifacts.thread = Some(report);
                self.page.put(view, section);
            }
            Err(error) => self.record(view, error),
        }
    }

    /// Threads 页：锁竞争与锁视图（§6.2 把 Locks 归在 Threads 之下）。
    pub fn load_locks(&mut self) {
        let view = View::Threads;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let Ok(lock) = LockService::from_service(&service) else {
            return;
        };
        let file = match self.page.path(view) {
            Ok(file) => file,
            Err(error) => return self.record(view, error),
        };
        let options = LockAnalyzeOptions {
            file,
            second_file: self.page.second_path(),
            top: self.page.top_n(),
        };
        match lock.analyze(&options) {
            Ok(report) => {
                let format = self.page.format();
                let section =
                    Section::from_render(anchor::LOCKS, LockReport::new(&report).render(format));
                self.page.artifacts.lock = Some(report);
                self.page.put(view, section);
            }
            Err(error) => self.record(view, error),
        }
    }

    /// Traces 页：OTLP 调用链分析。
    pub fn load_traces(&mut self) {
        let view = View::Traces;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let Ok(trace) = TraceService::from_service(&service) else {
            return;
        };
        let file = match self.page.path(view) {
            Ok(file) => file,
            Err(error) => return self.record(view, error),
        };
        let options = TraceAnalyzeOptions {
            file,
            thread_dump: self.page.second_path(),
            focus: None,
            max_hops: None,
        };
        match trace.analyze(&options) {
            Ok(report) => {
                let format = self.page.format();
                let section =
                    Section::from_render(anchor::TRACES, TraceReport::new(&report).render(format));
                self.page.artifacts.trace = Some(report);
                self.page.put(view, section);
            }
            Err(error) => self.record(view, error),
        }
    }

    /// Diagnostics 页：八要素闸门判定（含 §16.2 的需确认操作）。
    pub fn load_diagnose(&mut self) {
        let view = View::Diagnostics;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let Ok(diagnostic) = DiagnosticService::from_service(&service) else {
            return;
        };
        let Some(operation) = DiagnosticOperation::parse(&self.page.operation) else {
            let known = DiagnosticOperation::ALL
                .iter()
                .map(|item| item.label())
                .collect::<Vec<_>>()
                .join("|");
            return self.record(
                view,
                JpaError::invalid_input(format!(
                    "诊断操作不在词表里（可用 {known}），收到: {}",
                    self.page.operation
                ))
                .with_operation("desktop.diagnose.operation")
                .with_module("jpa-app-desktop"),
            );
        };
        let pid = match self.page.pid_value(view) {
            Ok(pid) => pid,
            Err(error) => return self.record(view, error),
        };
        let options = DiagnoseOptions {
            production: self.page.production,
            ..DiagnoseOptions::default()
        };
        match diagnostic.diagnose(operation, pid, &options) {
            Ok(report) => {
                let format = self.page.format();
                let section = Section::from_render(
                    anchor::GATE,
                    DiagnosticReport::new(&report).render(format),
                );
                self.page.note(
                    view,
                    format!(
                        "操作 {} / PID {pid} / 生产档 {}：放行 {}，退出码 {}",
                        operation.label(),
                        self.page.production,
                        if report.admitted { "是" } else { "否" },
                        report.exit_code.as_i32()
                    ),
                );
                self.page.artifacts.diagnose = Some(report);
                self.page.put(view, section);
            }
            Err(error) => self.record(view, error),
        }
    }

    /// Investigations 页：一次异常检测（选项构造与 anomaly-detection Skill 同口径）。
    pub fn load_detect(&mut self) {
        let view = View::Investigations;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let Ok(diagnosis) = DiagnosisService::from_service(&service) else {
            return;
        };
        let options = match self.detect_options(view) {
            Ok(options) => options,
            Err(error) => return self.record(view, error),
        };
        match diagnosis.detect(&options) {
            Ok(report) => {
                let format = self.page.format();
                let section = Section::from_render(
                    anchor::DETECT,
                    AnomalyReport::for_detect(&report).render(format),
                );
                self.page.artifacts.detect = Some(report);
                self.page.put(view, section);
            }
            Err(error) => self.record(view, error),
        }
    }

    /// 检测选项：逐字段对齐 `skills.rs` 的 anomaly-detection 构造。
    fn detect_options(&self, view: View) -> Result<DetectOptions, JpaError> {
        Ok(DetectOptions {
            dataset_id: self.page.dataset(view)?,
            target: self.page.entity(view)?,
            // 空域表 = 八域全跑；空绑定 = 信号槽全部按未接线计入 `unwired_slots`。
            domains: Vec::new(),
            bindings: Vec::new(),
            window: self.page.window(view)?,
            comparability: self.page.comparable(view)?,
            impact_share: 0.0,
            freshness_budget_ms: 0,
            persist: true,
        })
    }

    /// Investigations 页：一次根因调查。
    pub fn load_root_cause(&mut self) {
        let view = View::Investigations;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let Ok(diagnosis) = DiagnosisService::from_service(&service) else {
            return;
        };
        let target = match self.page.entity(view) {
            Ok(target) => target,
            Err(error) => return self.record(view, error),
        };
        let window = match self.page.window(view) {
            Ok(window) => window,
            Err(error) => return self.record(view, error),
        };
        if self.page.problem.trim().is_empty() {
            return self.record(view, missing(view, "问题陈述"));
        }
        let scope = match jpa_application::parse_target_scope("scope", self.page.scope.trim()) {
            Ok(scope) => scope,
            Err(_) => match jpa_application::TargetScope::ALL.first() {
                Some(default) => *default,
                None => return self.record(view, missing(view, "目标作用域")),
            },
        };
        let anomaly_refs = diagnosis
            .anomalies_for_target(&target)
            .map(|rows| rows.into_iter().map(|row| row.id).collect())
            .unwrap_or_default();
        let options = AnalyzeOptions {
            session_id: self.page.session(view).unwrap_or_default(),
            target,
            scope,
            problem_statement: self.page.problem.trim().to_string(),
            symptom: self.page.symptom(),
            // 桌面侧本轮不给嗅探旋钮：它需要一个「选 K 份已分析 JSON」的文件
            // 选择器与一份逐份回执的面板，那是 UI 设计而不是命令透传。
            sniff_symptom: false,
            sniff_inputs: Vec::new(),
            window,
            baseline: None,
            anomaly_refs,
            evidence_refs: Vec::new(),
            clock_source: None,
            environment: None,
            workload: None,
            application_version: None,
            data_quality: jpa_application::QualityState::default(),
            constraints: None,
            pid: 0,
            production: false,
            persist: true,
        };
        match diagnosis.analyze(&options) {
            Ok(report) => {
                let session = report.session_id.clone();
                let format = self.page.format();
                let section = Section::from_render(
                    anchor::ROOT_CAUSE,
                    RootCauseReport::new(&report).render(format),
                );
                self.page.session_id = session;
                self.page.artifacts.analysis = Some(report);
                self.page.put(view, section);
            }
            Err(error) => self.record(view, error),
        }
    }

    /// Investigations 页：基线看板。
    pub fn load_baselines(&mut self) {
        let view = View::Investigations;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let Ok(diagnosis) = DiagnosisService::from_service(&service) else {
            return;
        };
        let target = self.page.target_id.trim().to_string();
        if target.is_empty() {
            return self.record(view, missing(view, "目标 ID"));
        }
        match diagnosis.baseline_board(&target) {
            Ok(board) => {
                let format = self.page.format();
                let section = Section::from_render(
                    anchor::BASELINES,
                    AnomalyReport::for_baselines(&board).render(format),
                );
                self.page.artifacts.baselines = Some(board);
                self.page.put(view, section);
            }
            Err(error) => self.record(view, error),
        }
    }

    /// Investigations 页：证据图（复用 `jpa-visualization::evidence` 模型）。
    pub fn load_evidence_graph(&mut self) {
        let view = View::Investigations;
        let Some(service) = self.service_for(view) else {
            return;
        };
        let Ok(diagnosis) = DiagnosisService::from_service(&service) else {
            return;
        };
        let session = match self.page.session(view) {
            Ok(session) => session,
            Err(error) => return self.record(view, error),
        };
        let facts = match diagnosis.graph_facts(&session) {
            Ok(facts) => facts,
            Err(error) => return self.record(view, error),
        };
        let input = DiagnosisGraphInput {
            problem: None,
            anomalies: &[],
            hypotheses: &facts.hypotheses,
            relations: &facts.relations,
            conclusions: &facts.conclusions,
            verifications: &[],
        };
        let graph = EvidenceGraph::build(&input);
        let mut lines = vec![
            format!("会话 {session}：假设 {} 条 / 关系边 {} 条 / 结论 {} 条", facts.hypotheses.len(), facts.relations.len(), facts.conclusions.len()),
            format!("图节点 {} 个，覆盖 {} 类；边 {} 条", graph.node_count(), graph.distinct_kinds(), graph.edges().len()),
            "异常节点本轮不入图：落库的是 PerformanceAnomaly，而图吃 AnomalyCandidate（多带 detector / rule 两个检测器侧字段，无表可存），反推等于伪造".to_string(),
            "验证结果节点同上：VerificationOutcome 需要 result_id 与假设的对应关系，本轮无落库通道".to_string(),
        ];
        lines.push("认识论地位分布：".to_string());
        for (status, count) in graph.epistemic_counts() {
            lines.push(format!("  {status} = {count}"));
        }
        for kind in EvidenceNodeKind::ALL {
            lines.push(format!(
                "  {} 节点 {} 个",
                kind.label(),
                graph.nodes_of(kind).len()
            ));
        }
        if !graph.annotations().is_empty() {
            lines.push(format!(
                "  关系边降级注记 {} 条（保留不画边：声明过但不算数）",
                graph.annotations().len()
            ));
            for annotation in graph.annotations() {
                lines.push(format!(
                    "    on={} 另一端={} 来源={} {}",
                    annotation.on,
                    annotation.counterpart,
                    annotation.source.label(),
                    annotation.explanation
                ));
            }
        }
        for dangling in graph.hypotheses_without_evidence_edge() {
            lines.push(format!(
                "  假设 {dangling} 没有任何证据边（不能进强结论档）"
            ));
        }
        for (left, right) in graph.contradictory_pairs() {
            lines.push(format!("  互斥对 {left} ↔ {right}"));
        }
        self.page.artifacts.facts = Some(facts);
        self.page.put(view, Section::new(anchor::EVIDENCE, lines));
    }

    /// Investigations 页：假设比较表（复用 `jpa-visualization::compare` 模型）。
    pub fn load_comparison(&mut self) {
        let view = View::Investigations;
        if self.page.artifacts.facts.is_none() {
            return self.page.note(
                view,
                format!(
                    "{}：先装载证据图（两者读同一份 graph_facts，不各查一次库）",
                    anchor::COMPARISON
                ),
            );
        }
        let Some(facts) = self.page.artifacts.facts.clone() else {
            return;
        };
        let inputs: Vec<HypothesisInput<'_>> = facts
            .hypotheses
            .iter()
            .map(|hypothesis| HypothesisInput {
                hypothesis,
                // 时间兼容性与机制合理性由引擎侧给出，本层没有这两项的观测，
                // 因此传 NotRecorded 而不是 0.0——§24.3 明令区分「未评估」与「评为 0」。
                temporal: Assessment::NotRecorded,
                mechanism: Assessment::NotRecorded,
                gap_assessed: false,
                plan: facts.plans.iter().find(|plan| {
                    Some(plan.id.as_str()) == hypothesis.verification_plan_id.as_deref()
                }),
            })
            .collect();
        let outcome = build_comparison(&ComparisonInput { rows: &inputs });
        let mut lines = Vec::new();
        match &outcome {
            ComparisonOutcome::Table(table) => {
                lines.push(format!(
                    "同一会话 {} 的 {} 条假设进入比较表（跨会话/跨目标在构造入口即被硬门拒绝）",
                    table.session_id(),
                    table.rows().len()
                ));
                lines.push(HypothesisComparisonTable::header().join(" | "));
                for row in table.rows() {
                    lines.push(row.cells().join(" | "));
                    let missing = row
                        .unrecorded_dimensions()
                        .iter()
                        .map(|dimension| format!("{dimension:?}"))
                        .collect::<Vec<_>>();
                    if !missing.is_empty() {
                        lines.push(format!("  └ 未记录维度：{}", missing.join(" / ")));
                    }
                }
            }
            ComparisonOutcome::Refused(reason) => {
                lines.push(format!(
                    "比较被拒（{}）：{}",
                    reason.tag(),
                    reason.explain()
                ));
            }
        }
        for hypothesis in &facts.hypotheses {
            let supporting = jpa_visualization::compare::EvidenceTally::tally(
                &hypothesis.supporting,
                jpa_domain::finding::EvidencePolarity::Supporting,
            );
            let contradicting = jpa_visualization::compare::EvidenceTally::tally(
                &hypothesis.contradicting,
                jpa_domain::finding::EvidencePolarity::Contradicting,
            );
            lines.push(format!("{} 支持侧 {}", hypothesis.id, supporting.render()));
            lines.push(format!(
                "{} 反证侧 {}",
                hypothesis.id,
                contradicting.render()
            ));
            let plan = facts.plans.iter().find(|record| {
                Some(record.id.as_str()) == hypothesis.verification_plan_id.as_deref()
            });
            lines.push(format!(
                "{} 验证代价 {}",
                hypothesis.id,
                VerificationCost::from_plan(plan).render()
            ));
        }
        self.page.put(view, Section::new(anchor::COMPARISON, lines));
    }

    /// Reports 页：把已装载产物按选定格式再渲染一遍（报告层单点，11 域同一口径）。
    pub fn load_reports(&mut self) {
        let view = View::Reports;
        let format = self.page.format();
        let mut lines = Vec::new();
        if !self.page.format_is_valid() {
            lines.push(format!(
                "格式串「{}」不被接受，已按 Markdown 渲染（合法值：json / markdown / md）",
                self.page.report_format
            ));
        }
        let artifacts = &self.page.artifacts;
        let loaded = artifacts.loaded();
        lines.push(format!("已装载产物 {loaded} 项；本页只做渲染，不做判定"));
        if let Some(report) = &artifacts.cpu {
            lines.push(format!("── CpuReport（{} 行）──", report.lines().len()));
            lines.extend(to_lines(CpuReport::new(report).render(format)));
        }
        if let Some(report) = &artifacts.memory {
            lines.push("── MemoryReport ──".to_string());
            lines.extend(to_lines(MemoryReport::new(report).render(format)));
        }
        if let Some(report) = &artifacts.gc {
            lines.push("── GcReport ──".to_string());
            lines.extend(to_lines(GcReport::new(report).render(format)));
        }
        if let Some(report) = &artifacts.thread {
            lines.push("── ThreadReport ──".to_string());
            lines.extend(to_lines(ThreadReport::new(report).render(format)));
        }
        if let Some(report) = &artifacts.lock {
            lines.push("── LockReport ──".to_string());
            lines.extend(to_lines(LockReport::new(report).render(format)));
        }
        if let Some(report) = &artifacts.trace {
            lines.push("── TraceReport ──".to_string());
            lines.extend(to_lines(TraceReport::new(report).render(format)));
        }
        if let Some(report) = &artifacts.sample {
            lines.push("── MonitorReport::sample ──".to_string());
            lines.extend(to_lines(MonitorReport::sample(report).render(format)));
        }
        if let Some(report) = &artifacts.series {
            lines.push("── MonitorReport::series ──".to_string());
            lines.extend(to_lines(MonitorReport::series(report).render(format)));
        }
        if let Some(report) = &artifacts.diagnose {
            lines.push("── DiagnosticReport ──".to_string());
            lines.extend(to_lines(DiagnosticReport::new(report).render(format)));
        }
        if let Some(report) = &artifacts.detect {
            lines.push("── AnomalyReport::for_detect ──".to_string());
            lines.extend(to_lines(AnomalyReport::for_detect(report).render(format)));
        }
        if let Some(board) = &artifacts.baselines {
            lines.push("── AnomalyReport::for_baselines ──".to_string());
            lines.extend(to_lines(AnomalyReport::for_baselines(board).render(format)));
        }
        if let Some(report) = &artifacts.analysis {
            lines.push("── RootCauseReport ──".to_string());
            lines.extend(to_lines(RootCauseReport::new(report).render(format)));
        }
        if loaded == 0 {
            lines.push(
                "没有任何已装载产物：Reports 页只渲染别的页算过的结果，自己不取数".to_string(),
            );
        }
        self.page.put(view, Section::new(anchor::REPORTS, lines));
    }

    /// Agent 页：装载 Skill 运行时并列出已注册 Skill 与能力健康度。
    pub fn load_agent_skills(&mut self) {
        let view = View::Agent;
        let Some(service) = self.service_for(view) else {
            return;
        };
        if self.page.runtime.is_none() {
            match SkillRuntime::local(&service) {
                Ok(runtime) => self.page.runtime = Some(runtime),
                Err(error) => {
                    return self.record(
                        view,
                        JpaError::analysis_failure(format!("Skill 运行时装载失败: {error:?}"))
                            .with_operation("desktop.agent.runtime")
                            .with_module("jpa-app-desktop"),
                    );
                }
            }
        }
        let Some(runtime) = self.page.runtime.as_ref() else {
            return;
        };
        let ids = runtime.skill_ids();
        let mut lines = vec![format!(
            "已注册 Skill {} 个（agent-core local 档：不做自然语言入口，**O3**）",
            ids.len()
        )];
        lines.extend(ids.iter().cloned());
        lines.push(format!(
            "能力注册表：{} 项能力描述",
            runtime.capabilities().descriptors().len()
        ));
        for (capability_id, version, health) in runtime.capabilities().health_report() {
            // 走 HealthStatus::disclose() 而不是 Debug：CLI `jpa skill list --capabilities`
            // 打的是同一枚字符串，§19.5 三入口对账比的是语义而不是枚举调试形态。
            lines.push(format!("  {capability_id} {version} {}", health.disclose()));
        }
        self.page.put(view, Section::new(anchor::SKILLS, lines));
    }

    /// Agent 页：跑一次 Skill 调用（六个步骤的唯一入口，含审批与证据引用）。
    pub fn run_agent_skill(&mut self) {
        let view = View::Agent;
        let Some(service) = self.service_for(view) else {
            return;
        };
        self.load_agent_skills();
        let skill = self.page.skill_id.trim().to_string();
        if skill.is_empty() {
            return self.record(view, missing(view, "Skill ID"));
        }
        // 幂等键：一次点击一个 UUIDv7，与 SkillRuntime 的 `session_id_of` 口径一致。
        let request_id = format!("desktop-{}", jpa_kernel::AuditCorrelationId::new());
        let mut request = SkillRequest::new(request_id.clone(), skill.clone());
        request.entry = "desktop".to_string();
        request.session_id = Some(self.page.session_id.clone()).filter(|value| !value.is_empty());
        request.arguments = self.page.arguments();
        let context = InvocationContext {
            principal: service.principal().to_string(),
            entry: "desktop".to_string(),
            // `None` = 人在场：Desktop 上每一条 Skill 调用都有用户点击，不是 Agent 自触发。
            agent_id: None,
            session_id: request.session_id.clone(),
            request_id: request_id.clone(),
        };
        let Some(runtime) = self.page.runtime.as_ref() else {
            return;
        };
        let outcome = runtime.run(&context, &request);
        let pending = runtime.pending_grants(&request_id);
        let mut lines = vec![
            format!(
                "调用 {skill}：最深到达步骤 {}，状态 {}，待消费凭证 {pending} 个",
                outcome.trace.stage, outcome.trace.status
            ),
            format!("幂等键 {}（重放不造第二条执行记录）", request_id),
        ];
        if let Some(code) = &outcome.trace.error_code {
            lines.push(format!("错误码 {code}"));
        }
        if let Some(result) = &outcome.result {
            lines.push(format!("结果状态 {}", result.status.label()));
            for (key, value) in &result.outputs {
                lines.push(format!("  {key} = {value}"));
            }
            if let Some(task_id) = &result.task_id {
                lines.push(format!("  关联任务 {task_id}"));
            }
        }
        if let Some(failure) = &outcome.failure {
            lines.push(format!("失败段 {failure:?}"));
        }
        // **O6**：诊断类 Skill 的限制说明原样透传，不在入口改写或省略。
        lines.push("限制与披露：".to_string());
        lines.extend(
            outcome
                .trace
                .disclosure
                .iter()
                .map(|item| format!("  {item}")),
        );
        // **O9**：审批永不自执行——这里只报告「有几个凭证在等人点」，不给批准按钮。
        if pending > 0 {
            lines.push(format!("{pending} 个凭证待人工消费；本入口不代为批准"));
        }
        self.page.outcome = Some(outcome);
        self.page.put(view, Section::new(anchor::SKILL_RUN, lines));
    }

    /// Agent 页：工具调用轨迹 + 计划/审批/证据引用 + 审计链。
    pub fn load_agent_trails(&mut self) {
        let view = View::Agent;
        let Some(runtime) = self.page.runtime.as_ref() else {
            return self.page.note(
                view,
                format!("{}：运行时尚未装载（先点「列出 Skill」）", anchor::TRAILS),
            );
        };
        let trails = runtime.trails();
        let mut lines = vec![format!("轨迹 {} 条", trails.len())];
        for trail in &trails {
            lines.push(format!(
                "{} {} v{} 段={} 状态={}{}",
                trail.request_id,
                trail.skill_id,
                trail.skill_version,
                trail.stage,
                trail.status,
                trail
                    .error_code
                    .as_ref()
                    .map(|code| format!(" 错误码={code}"))
                    .unwrap_or_default()
            ));
            for disclosure in &trail.disclosure {
                lines.push(format!("  · {disclosure}"));
            }
        }
        if trails.is_empty() {
            lines.push("本会话还没有任何 Skill 调用：轨迹表随第一次 run 长出".to_string());
        }
        self.page.put(view, Section::new(anchor::TRAILS, lines));

        // 计划与审批：来自 Investigations 页已装载的根因报告（同一份产物，不重算）。
        let mut plan_lines = Vec::new();
        match self.page.artifacts.analysis.as_ref() {
            Some(report) => {
                plan_lines.push(format!(
                    "会话 {} 的验证计划 {} 条（**O5**：计划只到「待授权」，本入口不执行）",
                    report.session_id,
                    report.plans.len()
                ));
                for plan in &report.plans {
                    plan_lines.push(format!(
                        "  计划 {} 准入={} 退出码={} {}",
                        plan.hypothesis_id,
                        plan.admitted,
                        plan.exit_code.as_i32(),
                        plan.gate_note.as_deref().unwrap_or("")
                    ));
                    for refusal in &plan.refusals {
                        plan_lines.push(format!("    └ 被拦要素：{refusal}"));
                    }
                    if let Some(reference) = &plan.audit_ref {
                        plan_lines.push(format!("    └ 审计引用 {reference}"));
                    }
                }
                for gap in &report.gaps {
                    plan_lines.push(format!("  证据缺口：{gap}"));
                }
            }
            None => plan_lines.push("还没有根因报告：先跑「根因调查」".to_string()),
        }
        self.page
            .put(view, Section::new(anchor::GRANTS, plan_lines));

        // 证据引用：图上每条节点都带身份，可回指 Finding / Evidence / Analysis Result。
        let mut evidence = Vec::new();
        if let Some(facts) = &self.page.artifacts.facts {
            evidence.push(format!(
                "可引用实体：假设 {} 条 / 关系边 {} 条 / 结论 {} 条（§16.3 四类引用中的三类）",
                facts.hypotheses.len(),
                facts.relations.len(),
                facts.conclusions.len()
            ));
            for hypothesis in &facts.hypotheses {
                evidence.push(format!(
                    "  假设 {} target={} 支持 {} 条 反证 {} 条",
                    hypothesis.id,
                    hypothesis.target.entity_id,
                    hypothesis.supporting.len(),
                    hypothesis.contradicting.len()
                ));
            }
        } else {
            evidence.push("还没有装载证据图（Investigations 页）".to_string());
        }
        if let Some(service) = self.service_handle().cloned() {
            let events = service.audit_events();
            evidence.push(format!(
                "审计链 {} 条（取 ApplicationService::audit_events）",
                events.len()
            ));
            for event in events.iter().rev().take(12) {
                evidence.push(format!(
                    "  seq={:?} type={:?} operation={:?}",
                    event.event_id, event.event_type, event.operation
                ));
            }
        }
        self.page.put(view, Section::new(anchor::AUDIT, evidence));
    }
}

// ---------------------------------------------------------------------------
// 报告结构 → 界面行（只读字段，不产生任何判定）
// ---------------------------------------------------------------------------

/// JVM 枚举报告 → 行。
fn inventory_lines(report: &JvmInventoryReport) -> Vec<String> {
    let mut lines = vec![
        format!(
            "确认 JVM {} 个 / 未确认候选 {} 个 / 来源分歧 {} 条 / 部分结果 {} / 退出码 {}",
            report.targets.len(),
            report.undetermined.len(),
            report.divergences.len(),
            report.partial,
            report.exit_code.as_i32()
        ),
        format!(
            "关联置信度上限：{}",
            report
                .confidence_limit
                .clone()
                .unwrap_or_else(|| "本轮无跨源关联".to_string())
        ),
    ];
    lines.extend(report.disclaimers.clone());
    for target in &report.targets {
        lines.push(format!("CONFIRMED {}", target_line(target)));
    }
    for candidate in &report.undetermined {
        lines.push(format!("候选 {}", target_line(candidate)));
    }
    for divergence in &report.divergences {
        lines.push(format!(
            "分歧 pid={} {} source={} {}",
            divergence.pid, divergence.kind, divergence.source, divergence.detail
        ));
    }
    if report.targets.is_empty() && report.undetermined.is_empty() {
        lines.push(
            "本轮没有枚举到任何 Java 进程候选（这是枚举结果，不是「系统上没有 JVM」）".to_string(),
        );
    }
    lines
}

/// 环境拓扑区块：三个枚举臂的命中与可用性。
fn source_lines(report: &JvmInventoryReport) -> Vec<String> {
    let mut lines = Vec::new();
    for hit in &report.source_hits {
        lines.push(format!(
            "{} => {}{}",
            hit.source,
            hit.state,
            hit.hits
                .map(|count| format!(" 命中 {count}"))
                .unwrap_or_else(|| " 命中数不可得（不是 0）".to_string())
        ));
    }
    if lines.is_empty() {
        lines.push("没有枚举来源参与本轮：ps / jcmd -l / /proc 三臂都未产出记录".to_string());
    }
    lines
}

fn target_line(target: &JvmTargetRow) -> String {
    format!(
        "pid={} uid={} exec={} verdict={} access={} sources={} evidence={}",
        target.pid,
        target.uid.map_or("-".to_string(), |uid| uid.to_string()),
        target.executable.clone().unwrap_or_else(|| "-".to_string()),
        target.verdict,
        target.access,
        if target.sources.is_empty() {
            "-".to_string()
        } else {
            target.sources.join("|")
        },
        target.evidence
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_state_uses_the_cli_default_format_and_top() {
        let page = PageData::fresh();
        assert_eq!(page.format(), ReportFormat::Markdown);
        assert_eq!(page.top_n(), jpa_application::DEFAULT_TOP);
        assert!(page.format_is_valid());
    }

    #[test]
    fn an_unknown_format_is_reported_instead_of_silently_switching() {
        let mut page = PageData::fresh();
        page.report_format = "pdf".to_string();
        assert!(!page.format_is_valid());
        // 渲染退回 Markdown，但界面必须能知道退回了（页面据此写披露）。
        assert_eq!(page.format(), ReportFormat::Markdown);
    }

    #[test]
    fn missing_inputs_are_errors_not_defaulted_values() {
        let page = PageData::fresh();
        assert!(page.dataset(View::Profiling).is_err());
        assert!(page.path(View::Memory).is_err());
        assert!(page.pid_value(View::Jvm).is_err());
        assert!(page.session(View::Investigations).is_err());
        assert!(page.entity(View::Investigations).is_err());
        assert!(page.window(View::Investigations).is_err());
        assert!(page.comparable(View::Investigations).is_err());
    }

    #[test]
    fn sections_are_keyed_by_view_and_overwrite_same_title() {
        let mut page = PageData::fresh();
        page.put(
            View::Jvm,
            Section::new(anchor::JVM_TARGETS, vec!["一".to_string()]),
        );
        page.put(
            View::Jvm,
            Section::new(anchor::TOPOLOGY, vec!["二".to_string()]),
        );
        page.put(
            View::Jvm,
            Section::new(anchor::JVM_TARGETS, vec!["三".to_string()]),
        );
        let sections = page.sections(View::Jvm);
        assert_eq!(sections.len(), 2, "同标题必须覆盖而不是追加");
        assert_eq!(sections[0].lines, vec!["三".to_string()]);
        assert!(page.sections(View::Memory).is_empty(), "别的页不受影响");
        page.clear(View::Jvm);
        assert!(page.sections(View::Jvm).is_empty());
    }

    #[test]
    fn reverse_window_is_rejected() {
        let mut page = PageData::fresh();
        page.window_from = "20".to_string();
        page.window_to = "10".to_string();
        assert!(page.window(View::Investigations).is_err());
        page.window_from = "10".to_string();
        page.window_to = "20".to_string();
        assert_eq!(page.window(View::Investigations).unwrap(), (10, 20));
    }

    #[test]
    fn comparability_accepts_the_three_declared_forms() {
        let mut page = PageData::fresh();
        // 空 = 未声明 → 缺参错误（与 CLI/Skill 同口径），不退回 `direct`。
        assert!(
            page.comparable(View::Investigations).is_err(),
            "可比性未声明时必须报错而不是替用户假设"
        );
        page.comparability = "direct".to_string();
        assert!(matches!(
            page.comparable(View::Investigations),
            Ok(ComparableState::Direct)
        ));
        page.comparability = "mapped".to_string();
        assert!(matches!(
            page.comparable(View::Investigations),
            Ok(ComparableState::Mapped)
        ));
        // 原因项的合法值就是 kernel 那一面词表（`IndeterminateReason::label`），
        // 入口不维护同义词；拿不到中文描述也算对：那不是一个可输入的声明。
        page.comparability = "because:NO_CLOCK_MAPPING".to_string();
        assert!(matches!(
            page.comparable(View::Investigations),
            Ok(ComparableState::Indeterminate(_))
        ));
        page.comparability = "maybe".to_string();
        assert!(page.comparable(View::Investigations).is_err());
    }

    #[test]
    fn skill_arguments_parse_into_a_sorted_map() {
        let mut page = PageData::fresh();
        page.skill_args = "dataset_id=018f-abc top=20 脏数据".to_string();
        let map = page.arguments();
        assert_eq!(map.len(), 2, "没有 = 的片段不进参数表");
        assert_eq!(map.get("top").map(String::as_str), Some("20"));
        assert!(map.contains_key("dataset_id"));
    }
}
