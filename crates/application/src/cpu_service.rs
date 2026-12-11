//! CPU 分析用例（Stage 6.1，WP-P4-004~008 的产品出口，JPA-09-003 §4.2.1）。
//!
//! 本模块是「库能力」与「产品入口」之间唯一的 CPU 分析接缝。它承担三件事，且只做
//! 这三件：
//!
//! 1. **取数**：按 `dataset_id` 从 `profile_sample_index` / `stack_trace` 读回领域
//!    对象（WP-P4-001 落库时写下的 `dataset_id` / `recording_id` 提升列就是为此存在
//!    的——语义判据不该退化成解 `metadata_json` 的全表扫）；
//! 2. **编排**：把 domain 对象喂给 `jpa-analysis-cpu`（聚合 / Self-Total / 热点 /
//!    质量）与 `jpa-visualization`（火焰图建树 / 布局 / 导出 / 差分）；
//! 3. **定性与定码**：把「部分成功」判成结构化字段，让 CLI 与 Desktop 都只读结论、
//!    不再各自比较字段（与 `DatasetReport::exit_code()` 同一模式）。
//!
//! **业务判定一条都不写在入口**：`app-cli` 与 `app-desktop` 拿的是同一个
//! [`CpuAnalysisReport`]，因此「CLI 出 3 个热点、Desktop 出 5 个」这类分叉在结构上
//! 不可能发生（DoD1）。
//!
//! # 两条刻意的口径选择
//!
//! 1. **本轮不并行**。计划 §Stage 3 说并行度决策留在 application 层，本层也确实保持
//!    了那个入口形状（[`Aggregator::absorb`] + `merge` 是幺半的，按样本切片投
//!    `task::CpuPool` 再 fold 即可，结果与顺序无关）。但不启用：POC-08 §9.1 的实测
//!    是并行只在键基数足够大时才有收益，而 `merge` 一旦返回 `None`（跨口径）分片结果
//!    就得回退重算，在没有实测数据标定阈值之前，单线程的确定性比一个未标定的加速比
//!    更有价值（POC-15 A8 教训：并行的第一笔代价是「两次运行结果不同」）。
//!    此裁定写入 P4 清单偏差项。
//! 2. **导出布局不做像素聚合**。POC-10 的分层聚合是为「帧时与节点数解耦」服务的，
//!    那是 UI 约束；写文件没有帧预算，拿它去砍节点等于让 `--flame-svg` 静默丢数据。
//!    因此 [`CpuService::build_flame`] 同时算两套布局：viewport 套描述「UI 会画什么」，
//!    export 套落进文件。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use jpa_domain::profile::{
    ComparabilityAssessment, ComparisonDimension, Normalization, NormalizationStrategy,
    ProfileMetric, ProfileType, Sample, Stack, WeightSemantics, WeightUnit,
};
use jpa_kernel::{DatasetId, ExitCode, JpaError, WorkspaceId};

use jpa_analysis_cpu::aggregate::{Aggregation, Aggregator};
use jpa_analysis_cpu::context::Refusal;
use jpa_analysis_cpu::hotspot::{hotspots, Axis, Entry, Hotspots, TopN};
use jpa_analysis_cpu::metric::{frame_metrics, Denominator, FrameMetrics, FrameTree};
use jpa_analysis_cpu::quality::{self, Assessment, Input as QualityInput, Observations};

use jpa_visualization::diff::{self, DiffBand, DiffOutcome, MatchPolicy};
use jpa_visualization::export::{json, svg};
use jpa_visualization::flame::{
    profile_type_tag, semantics_tag, unit_tag, FlameGraphDataset, FlameTreeBuilder, WeightBasis,
};
use jpa_visualization::layout::{check_geometry, Layout, LayoutOptions};
// C10 / D-338：报告 DTO 已迁出为 `jpa-report`（本层只做取数与组装），
// 这里保留既有路径以免入口与测试的 import 被动漂移。
use jpa_report::model::cpu::trim;
pub use jpa_report::model::cpu::{
    AxisTable, CpuAnalysisReport, DiffSummary, FlameSummary, FrameRow, HotspotRow,
    IdentityCheckRow, QualityBlock, QualityFindingRow,
};

/// 火焰图布局的默认画布宽度（像素）。
///
/// 与 `app-desktop` 的实际面板宽度无关——那是 UI 的事；本层要的是一个**跨入口稳定**
/// 的导出宽度，否则同一个数据集两次运行得到的图宽度会随无关因素变化，而 POC-10 的
/// 「节点数上界 ≈ 像素宽 / 阈值 × 深度带」结论正是绑在这个值上。
pub const DEFAULT_CANVAS_WIDTH_PX: f32 = 1200.0;

/// `--top` 的缺省值（四轴各取前 10）。
pub const DEFAULT_TOP: usize = 10;

/// 报告里逐帧/逐节点明细的行数下限（超出部分只报总条数，不刷全表）。
///
/// 这是「默认不要把 75 行帧表喷进终端」的防刷屏阀，不是能力上限：`--top` 大于它时
/// 明细跟着 `--top` 走（见 [`CpuService::analyze`]）。缺它则 `--top 1` 会连一行帧都看不到。
pub const DETAIL_LIMIT: usize = 20;

/// 差分模式（计划 §6.1 的 `--diff baseline|window|version`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffMode {
    /// 与另一个已导入的数据集（基线 Profile）差分
    Baseline,
    /// 同一 Profile 内的时间窗差分
    Window,
    /// 同一数据集不同版本之间的差分
    Version,
}

impl DiffMode {
    /// 机器可读标签。
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Baseline => "BASELINE",
            Self::Window => "WINDOW",
            Self::Version => "VERSION",
        }
    }

    /// 解析 CLI 取值。
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "baseline" => Some(Self::Baseline),
            "window" => Some(Self::Window),
            "version" => Some(Self::Version),
            _ => None,
        }
    }
}

/// `--profile-type` 的取值解析（唯一入口，入口层不得自建第二张映射表）。
///
/// 不接受把 `unknown` 写成显式取值：调用方要么声明类型，要么干脆不声明（本层按
/// 「未声明」处理并在报告里披露）。把「我不知道」做成一个可输入的字符串，会让它
/// 看起来像一种统计口径。
#[must_use]
pub fn parse_profile_type(text: &str) -> Option<ProfileType> {
    match text.trim().to_ascii_lowercase().as_str() {
        "cpu" | "cpu-sampling" | "cpusampling" | "itimer" | "cycles" => {
            Some(ProfileType::CpuSampling)
        }
        "wall" | "wall-clock" | "wallclock" | "wallclock-sampling" => {
            Some(ProfileType::WallClockSampling)
        }
        "alloc" | "allocation" | "allocation-sampling" => Some(ProfileType::AllocationSampling),
        "lock" | "lock-contention" | "lockcontention" | "lockcontested" => {
            Some(ProfileType::LockContentionSampling)
        }
        _ => None,
    }
}

/// `--weight-unit` 的取值解析。
///
/// 查表直接复用 [`jpa_data_access::entity_store::profile::weight_unit_for_label`]：单位
/// 声明的合法同义词只有一份（导入侧写的就是它），在入口层再列一面同义词表必然漂移。
/// 与 [`parse_profile_type`] 同理，不接受 `unknown` 作为一种可输入的声明。
#[must_use]
pub fn parse_weight_unit(text: &str) -> Option<WeightUnit> {
    jpa_data_access::entity_store::profile::weight_unit_for_label(text)
}

/// `jpa cpu quality` 的产物。
#[derive(Debug, Clone, Serialize)]
pub struct ProfileQualityReport {
    /// 数据集身份
    pub dataset_id: String,
    /// 工作区身份
    pub workspace_id: String,
    /// Profile 类型
    pub profile_type: String,
    /// 样本条数
    pub samples: usize,
    /// 栈条数
    pub stacks: usize,
    /// 质量摘要
    pub quality: QualityBlock,
    /// 结论
    pub conclusions: Vec<String>,
}

impl ProfileQualityReport {
    /// 退出码：读不到数据是 `DataIncomplete`；出现 `HIGH`/`CRITICAL` 也是（质量问题
    /// 会让后续分析的数字失去意义）；有其余发现是 `PartialSuccess`。
    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        if self.samples == 0 {
            return ExitCode::DataIncomplete;
        }
        match self.quality.max_severity.as_str() {
            "HIGH" | "CRITICAL" => ExitCode::DataIncomplete,
            _ if !self.quality.findings.is_empty() || !self.quality.complete => {
                ExitCode::PartialSuccess
            }
            _ => ExitCode::Success,
        }
    }

    /// 人读渲染。
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let mut out = vec![format!(
            "数据集 {} · Profile 类型 {} · 样本 {} 条 / 栈 {} 条",
            self.dataset_id, self.profile_type, self.samples, self.stacks
        )];
        for line in &self.conclusions {
            out.push(format!("结论：{line}"));
        }
        out.push(format!(
            "检测器 {} · 四维{} · 最严重档位 {}",
            self.quality.detector_version,
            if self.quality.complete {
                "全部完成"
            } else {
                "存在未判定项"
            },
            self.quality.max_severity
        ));
        if self.quality.findings.is_empty() {
            out.push("未发现质量问题（注意：这不等于证明数据干净）。".to_string());
        }
        for finding in &self.quality.findings {
            out.push(format!("  {}", finding.line()));
        }
        out.push("原始观测量：".to_string());
        for (key, value) in &self.quality.observations {
            out.push(format!("  {key} = {value}"));
        }
        out
    }
}

/// 一次分析的输入选项（全部有默认值，CLI 的 `--` 逐项对应）。
#[derive(Debug, Clone)]
pub struct CpuAnalyzeOptions {
    /// `--profile-type cpu|wall`
    pub profile_type: Option<ProfileType>,
    /// `--top N`：四轴各取前 N，同时抬高 Self/Total 明细的行数上限
    pub top: usize,
    /// `--flame-json PATH`
    pub flame_json: Option<PathBuf>,
    /// `--flame-svg PATH`
    pub flame_svg: Option<PathBuf>,
    /// `--diff baseline|window|version`
    pub diff: Option<DiffMode>,
    /// `--baseline <DATASET_ID>`（`--diff baseline` 的另一侧）
    pub baseline: Option<DatasetId>,
    /// `--width PX`（导出用画布宽度）
    pub canvas_width_px: f32,
    /// 键预算上限：超出的键并入残量而不是无界增长（§风险表「大规模内存失控」）
    pub key_limit: Option<usize>,
    /// `--weight-unit samples|nanos|millis|micros|bytes`：collapsed 不含单位声明时的补齐口
    /// （单位只能由声明提供，不从 Profile 类型倒推）
    pub weight_unit: Option<WeightUnit>,
}

impl Default for CpuAnalyzeOptions {
    fn default() -> Self {
        Self {
            profile_type: None,
            top: DEFAULT_TOP,
            flame_json: None,
            flame_svg: None,
            diff: None,
            baseline: None,
            canvas_width_px: DEFAULT_CANVAS_WIDTH_PX,
            key_limit: None,
            weight_unit: None,
        }
    }
}

/// 建火焰图的中间产物（一次建树，两套布局）。
struct FlameBuild {
    dataset: FlameGraphDataset,
    /// 按像素聚合的布局：描述「UI 会画什么」
    viewport: Layout,
    /// 不聚合的布局：落进导出文件，一个节点都不丢
    export: Layout,
}

impl FlameBuild {
    fn summary(&self) -> FlameSummary {
        let accounting = &self.viewport.accounting;
        let dataset = &self.dataset;
        FlameSummary {
            node_count: dataset.tree.node_count(),
            max_depth: dataset.tree.max_depth,
            root_total: dataset.tree.root_total(),
            stacks_absorbed: dataset.tree.stats.stacks_absorbed,
            frames_merged: dataset.tree.stats.frames_merged,
            refused_stacks: dataset.tree.stats.refused_stacks,
            invalid_weights: dataset.tree.stats.invalid_weights,
            zero_weight_nodes: dataset.tree.stats.zero_weight_nodes,
            incomplete_nodes: dataset.tree.stats.incomplete_nodes,
            truncated_stacks: dataset.tree.stats.truncated_stacks,
            // 只问 `has_width()` 这个判据本身，不在本层复举枚举分支
            basis_kind: if dataset.basis.has_width() {
                "WIDTH_FROM_AGGREGATED_WEIGHT"
            } else {
                "COUNT_ONLY_NO_WIDTH"
            }
            .to_string(),
            unit_label: dataset.basis.unit_label(),
            drawn: accounting.drawn,
            undrawn: accounting.undrawn,
            weight_conserved: accounting.is_conserved(),
            viewport_visible: self.viewport.visible_rects().len(),
            geometry_violations: check_geometry(&dataset.tree, &self.viewport),
            disclosure: accounting
                .disclosure()
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect(),
            exported_nodes: self.export.rects.len(),
            exported: Vec::new(),
        }
    }
}

/// CPU 分析用例。
#[derive(Debug, Clone)]
pub struct CpuService {
    store: jpa_data_access::EntityStore,
    /// 数据集登记表：区分「id 根本没登记」与「登记了但不是 Profile」两条码的唯一依据。
    datasets: jpa_data_access::DatasetRepository,
    workspace_id: WorkspaceId,
}

impl CpuService {
    /// 复用已打开的工作区存储。
    #[must_use]
    pub fn new(store: jpa_data_access::EntityStore, workspace_id: WorkspaceId) -> Self {
        let datasets = jpa_data_access::DatasetRepository::new(store.storage().clone());
        Self {
            store,
            datasets,
            workspace_id,
        }
    }

    /// 由应用服务装配（与 `import_service()` 同生同死：`--ephemeral` 直接报错）。
    ///
    /// 走 `ImportService` 已有的管线取存储句柄，而不是再开一次库：同一进程内两份
    /// `Storage` 意味着两条连接，那会让「刚导入完立刻分析」读到旧快照。
    pub fn from_service(service: &crate::service::ApplicationService) -> Result<Self, JpaError> {
        let imports = service.import_service()?;
        let storage = imports.pipeline().storage().clone();
        Ok(Self::new(
            jpa_data_access::EntityStore::new(storage),
            service.workspace_id()?,
        ))
    }

    /// 按数据集读回样本与栈（WP-P4-001 落库通道的读侧）。
    pub fn rows(&self, dataset_id: DatasetId) -> Result<(Vec<Sample>, Vec<Stack>), JpaError> {
        let scope = dataset_id.to_string();
        let samples: Vec<Sample> = self.store.find("dataset_id", scope.clone())?;
        let stacks: Vec<Stack> = self.store.find("dataset_id", scope)?;
        Ok((samples, stacks))
    }

    /// 把调用方的 `--profile-type` / `--weight-unit` 施加到一批读回样本上，返回补齐条数。
    ///
    /// 查表只走 `data-access` 那一份（[`jpa_data_access::entity_store::profile::declare_weight_semantics`]），
    /// 本层不重写语义矩阵。候选侧与基线侧共用本函数：一次声明只可能被用户给出一次，
    /// 若基线不补齐，它就永远是 `Unknown` 宽度口径，差分在能算的情况下也出不来数字。
    fn declare(&self, samples: &mut [Sample], options: &CpuAnalyzeOptions) -> usize {
        let Some(declared) = options.profile_type else {
            return 0;
        };
        let mut backfilled = 0usize;
        for sample in samples {
            if jpa_data_access::entity_store::profile::declare_weight_semantics(
                sample,
                declared,
                options.weight_unit,
            ) {
                backfilled += 1;
            }
        }
        backfilled
    }

    /// 一条 Profile 样本都没读到时如何报错。
    ///
    /// 两种失败必须分码，否则脚本无法判断该换 id 还是该换文件：
    /// * id 未登记 → `TARGET_NOT_FOUND`（4），与 `data inspect <id>` 同一口径；
    /// * id 登记了但不是 Profile 数据集 → `DATA_INCOMPLETE`（12），数字不存在而不是错参数。
    fn no_rows(&self, dataset_id: DatasetId, operation: &str, why: &str) -> JpaError {
        let record = self.datasets.require(dataset_id, operation);
        let record = match record {
            Ok(record) => record,
            // 未登记：`require` 已经把退出码定成 4，直接沿用它的文案
            Err(error) => return error,
        };
        JpaError::invalid_input(format!(
            "数据集 {dataset_id}（类型 {}）没有已落库的 Profile 样本：{why}",
            record.dataset_type.label()
        ))
        .with_exit_code(ExitCode::DataIncomplete)
        .with_operation(operation.to_string())
        .with_module("jpa-application")
        .with_target(dataset_id.to_string())
    }

    /// 分析一个数据集（计划 §6.1 的 `jpa cpu analyze --dataset`）。
    ///
    /// 失败口径：只有「数据集里一条 Profile 样本都没有」才是错误（用户给错了 id）；
    /// 样本读到了但口径不合（权重未声明、跨 Recording）不是错误，而是 **Partial
    /// Result**——数字照出、拒绝照记、`confidence_limit` 照填。
    pub fn analyze(
        &self,
        dataset_id: DatasetId,
        options: &CpuAnalyzeOptions,
    ) -> Result<CpuAnalysisReport, JpaError> {
        // 参数矛盾要在读库之前就说：不能因为「一条可加性口径都没建立」先走了无口径
        // 分支，就把「要差分却没给基线」这句话吞掉——用户会以为差分跑了。
        if options.diff == Some(DiffMode::Baseline) && options.baseline.is_none() {
            return Err(JpaError::invalid_input(
                "--diff baseline 需要 --baseline <DATASET_ID> 指定基线数据集",
            )
            .with_operation("cpu.analyze")
            .with_module("jpa-application"));
        }
        let (mut samples, stacks) = self.rows(dataset_id)?;
        if samples.is_empty() {
            return Err(self.no_rows(
                dataset_id,
                "cpu.analyze",
                "profile_sample_index 里没有 dataset_id 匹配的行",
            ));
        }
        let by_id: BTreeMap<String, &Stack> = stacks
            .iter()
            .map(|stack| (stack.stack_id.to_string(), stack))
            .collect();
        // collapsed 导出物既不含事件类型也不声明权重单位，导入时两者只能落 `Unknown`
        // （§8.4 禁止默认成 CPU）。调用方在这里声明，才把口径补齐——查表只有 data-access
        // 那一份，本层不重写（两份表必然漂移）。已带语义的样本一律不改：`--profile-type wall`
        // 不能把 CPU 时间重贴成墙上时间（§13.4 第 1 条）。
        let semantics_from_caller = self.declare(&mut samples, options);
        // 口径来源优先级：调用方声明 > 落库的 sample_type（读已声明字段，不是猜）> Unknown。
        let inferred = infer_profile_type(&samples);
        let profile_type = match options.profile_type {
            Some(declared) => declared,
            None if inferred != ProfileType::Unknown => inferred,
            None => ProfileType::Unknown,
        };

        // ---- 聚合 + inclusive 树 ----
        let mut aggregator = match options.key_limit {
            Some(limit) => Aggregator::with_key_budget(profile_type, 0, Some(limit)),
            None => Aggregator::new(profile_type, 0),
        };
        let mut tree = FrameTree::new(profile_type);
        let mut without_stack = 0usize;
        for sample in &samples {
            let Some(stack) = stack_of(sample, &by_id) else {
                // 无栈引用的样本仍进合计（权重是真的），但没有栈就没有 Self/Total 分解，
                // 这一笔必须记账而不是静默跳过（§18.4-1 顺序与完整性）
                without_stack += 1;
                continue;
            };
            let _ = aggregator.absorb(stack, sample);
            let _ = tree.absorb(stack, sample);
        }
        tree.sort();

        // `finish` 消费 `Aggregator`，而「一条可加性口径都没建立」的分支恰恰需要它的
        // 账面（观测了多少条、各自被什么理由拒），所以必须在读结果之前先抄下来。
        let observed = aggregator.observed();
        let refusals = refusal_rows(aggregator.refusals().entries());
        let Some(aggregation) = aggregator.finish() else {
            return Ok(self.no_scope_report(
                dataset_id,
                &samples,
                &stacks,
                profile_type,
                options.profile_type.is_some(),
                without_stack,
                observed,
                refusals,
                semantics_from_caller,
            ));
        };

        let denominator = Denominator::GrandTotalWeight;
        let limit = options.top.max(1);
        let picked: Hotspots = hotspots(&aggregation, &tree, limit, &denominator);
        let hotspots = Axis::ALL
            .iter()
            .map(|axis| axis_table(picked.of(*axis), &aggregation))
            .collect();

        // ---- Self / Total 两套数字 ----
        let mut metrics = frame_metrics(&aggregation, &denominator);
        // 排序统一「Total 降序 + 键升序」，与 analysis 层的 `ORDER_RULE` 同判据，
        // 于是同一个数据集两次运行的明细行顺序逐位相同
        metrics.sort_by(|a, b| {
            b.total_weight
                .total_cmp(&a.total_weight)
                .then_with(|| a.key.display().cmp(b.key.display()))
        });
        let frame_rows_total = metrics.len();
        // 明细行数随 `--top` 放宽：`--top` 是「这次要看多细」的唯一旋钮，把它只喂给四轴
        // Top-N、明细却钉死在 [`DETAIL_LIMIT`]，会让「把 top 调到覆盖全表」这种对账用法
        // 根本无法表达（golden 期望表是逐帧的）。取 `max` 而不是直接替换，是为了让缺省
        // 输出的明细行数保持稳定——`--top` 的缺省值 10 比防刷屏下限 20 更小。
        let detail_limit = options.top.max(DETAIL_LIMIT);
        let frames = metrics.iter().take(detail_limit).map(frame_row).collect();
        let check = tree.identity_check();
        let identity_check = IdentityCheckRow {
            checked: check.checked,
            held: check.held,
            violated: check.violated,
            subtree_violated: check.subtree_violated,
        };
        let mut flame_summary: Option<FlameSummary> = None;

        // ---- 火焰图建树 + 布局 + 差分 + 导出 ----
        // 顺序是有意的：差分要读候选侧已建好的树，所以必须排在建树之后；而落盘排在
        // 最后，这样「差分被拒」也能反映到 `FlameSummary` 之外的退出码上。
        let mut flame = self.build_flame(&samples, &by_id, profile_type, dataset_id, options);
        let diff_summary = match options.diff {
            None => None,
            Some(mode) => {
                Some(self.diff(mode, dataset_id, options, flame.as_ref(), profile_type)?)
            }
        };
        if let Some(build) = flame.as_mut() {
            let mut summary = build.summary();
            if let Some(path) = &options.flame_json {
                emit(
                    &mut summary.exported,
                    path,
                    &json::to_json(&build.dataset, Some(&build.export)),
                );
            }
            if let Some(path) = &options.flame_svg {
                emit(
                    &mut summary.exported,
                    path,
                    &svg::to_svg(&build.dataset, &build.export),
                );
            }
            flame_summary = Some(summary);
        }

        self.assemble(
            dataset_id,
            &samples,
            &stacks,
            &aggregation,
            hotspots,
            frames,
            frame_rows_total,
            identity_check,
            flame_summary,
            diff_summary,
            profile_type,
            without_stack,
            semantics_from_caller,
            denominator.basis(),
            denominator.resolve(&aggregation),
        )
    }

    /// 交给入口画火焰图 widget 的**建模出口**（WP-P9-009，Desktop Profiling 页）。
    ///
    /// 为什么单开一个方法而不是让入口自己 `FlameTreeBuilder`：建树的口径裁决
    /// （`absorb_stack` 内部的 `may_sum_with`、`WeightBasis` 的三档选择、`declare`
    /// 补齐单位）全部在本文件，入口复制一份就必然与 `analyze` 的账面分叉——
    /// 「报告说拒收 17 条、图上少 3 个节点」这种不一致无法被任何测试抓到。
    /// 本方法走的是与 [`Self::analyze`] 完全同一条建树路径（同一个
    /// [`Self::build_flame`]），只是把两套布局留在服务端、只把树交出去。
    pub fn flame_dataset(
        &self,
        dataset_id: DatasetId,
        options: &CpuAnalyzeOptions,
    ) -> Result<std::sync::Arc<jpa_visualization::flame::FlameGraphDataset>, JpaError> {
        let operation = "cpu.flame_dataset";
        let (mut samples, stacks) = self.rows(dataset_id)?;
        if samples.is_empty() {
            return Err(self.no_rows(
                dataset_id,
                operation,
                "profile_sample_index 里没有 dataset_id 匹配的行",
            ));
        }
        let by_id: BTreeMap<String, &Stack> = stacks
            .iter()
            .map(|stack| (stack.stack_id.to_string(), stack))
            .collect();
        self.declare(&mut samples, options);
        let inferred = infer_profile_type(&samples);
        let profile_type = match options.profile_type {
            Some(declared) => declared,
            None if inferred != ProfileType::Unknown => inferred,
            None => ProfileType::Unknown,
        };
        let build = self
            .build_flame(&samples, &by_id, profile_type, dataset_id, options)
            .ok_or_else(|| {
                JpaError::analysis_failure("建树或布局失败：没有任何样本能被吸收进火焰图树")
                    .with_operation(operation)
                    .with_module("jpa-application")
            });
        build.map(|FlameBuild { dataset, .. }| std::sync::Arc::new(dataset))
    }

    /// 质量检测（计划 §6.1 的 `jpa cpu quality`，四维在 WP-P4-003 已实现）。
    pub fn quality(&self, dataset_id: DatasetId) -> Result<ProfileQualityReport, JpaError> {
        let (samples, stacks) = self.rows(dataset_id)?;
        if samples.is_empty() {
            return Err(self.no_rows(dataset_id, "cpu.quality", "没有样本就无从判定四维质量"));
        }
        let profile_type = infer_profile_type(&samples);
        let block = quality_block(&samples, &stacks, &dataset_id.to_string(), profile_type);
        let mut conclusions = vec![format!(
            "样本 {} 条 / 栈 {} 条，最严重档位 {}",
            samples.len(),
            stacks.len(),
            block.max_severity
        )];
        if !block.complete {
            conclusions.push("四维检测存在未判定项（缺证据不等于正常）".to_string());
        }
        if block.unmappable > 0 {
            conclusions.push(format!(
                "{} 条发现无法映射到 §21.2 统一质量模型，只在本报告披露（P4 清单已登记）",
                block.unmappable
            ));
        }
        Ok(ProfileQualityReport {
            dataset_id: dataset_id.to_string(),
            workspace_id: self.workspace_id.to_string(),
            profile_type: profile_type_tag(profile_type).to_string(),
            samples: samples.len(),
            stacks: stacks.len(),
            quality: block,
            conclusions,
        })
    }

    /// 把各段拼成最终报告（`analyze` 的两个出口共用，避免两份字段口径）。
    #[allow(clippy::too_many_arguments)]
    fn assemble(
        &self,
        dataset_id: DatasetId,
        samples: &[Sample],
        stacks: &[Stack],
        aggregation: &Aggregation,
        hotspots: Vec<AxisTable>,
        frames: Vec<FrameRow>,
        frame_rows_total: usize,
        identity_check: IdentityCheckRow,
        flame: Option<FlameSummary>,
        diff: Option<DiffSummary>,
        profile_type: ProfileType,
        without_stack: usize,
        semantics_from_caller: usize,
        denominator: String,
        denominator_value: f64,
    ) -> Result<CpuAnalysisReport, JpaError> {
        let refusals = refusal_rows(aggregation.refusals().entries());
        let quality = quality_block(samples, stacks, &dataset_id.to_string(), profile_type);
        let degraded = !refusals.is_empty()
            || aggregation.completeness_note().is_some()
            || identity_check.violated > 0
            || without_stack > 0
            || diff
                .as_ref()
                .is_some_and(|summary| summary.rejected.is_some());
        Ok(CpuAnalysisReport {
            dataset_id: dataset_id.to_string(),
            workspace_id: self.workspace_id.to_string(),
            profile_type: profile_type_tag(profile_type).to_string(),
            profile_type_declared: profile_type != ProfileType::Unknown,
            semantics_from_caller,
            recordings: recordings_of(samples),
            samples: samples.len(),
            stacks: stacks.len(),
            samples_without_stack: without_stack,
            observed: aggregation.observed(),
            absorbed: aggregation.absorbed(),
            total_weight: aggregation.total_weight(),
            total_count: aggregation.total().count(),
            weight_unit: unit_tag(aggregation.total().unit()).to_string(),
            weight_semantics: semantics_tag(aggregation.total().semantics()).to_string(),
            weight_is_exact: aggregation.weight_is_exact(),
            // 采样周期只能由采集器声明，collapsed 导出物没有这个字段，因此这里必须报
            // 「未声明」而不是替它默认一个 10ms（§13.4 第 3 条正是靠这句话才成立）
            period_is_declared: aggregation.scope().period_is_declared(),
            denominator,
            denominator_value,
            weight_is_conserved: aggregation.weight_is_conserved(),
            completeness_note: aggregation.completeness_note(),
            refusals: refusals.clone(),
            hotspots,
            frames,
            frame_rows_total,
            identity_check,
            flame,
            diff,
            quality,
            caveats: cited_caveats(),
            confidence_limit: degraded
                .then(|| confidence_limit_of(aggregation, &refusals, without_stack)),
            provenance: provenance_of(dataset_id, samples, stacks),
        })
    }

    /// 一条样本都没能建立可加性口径时的报告：数字全空，但拒绝账面照出。
    #[allow(clippy::too_many_arguments)]
    fn no_scope_report(
        &self,
        dataset_id: DatasetId,
        samples: &[Sample],
        stacks: &[Stack],
        profile_type: ProfileType,
        declared: bool,
        without_stack: usize,
        observed: u64,
        refusals: Vec<(String, String, u64)>,
        semantics_from_caller: usize,
    ) -> CpuAnalysisReport {
        let first = samples.first();
        CpuAnalysisReport {
            dataset_id: dataset_id.to_string(),
            workspace_id: self.workspace_id.to_string(),
            profile_type: profile_type_tag(profile_type).to_string(),
            profile_type_declared: declared,
            semantics_from_caller,
            recordings: recordings_of(samples),
            samples: samples.len(),
            stacks: stacks.len(),
            samples_without_stack: without_stack,
            observed,
            absorbed: 0,
            total_weight: 0.0,
            total_count: 0,
            weight_unit: first
                .map(|sample| unit_tag(sample.weight.unit).to_string())
                .unwrap_or_else(|| "UNKNOWN".to_string()),
            weight_semantics: first
                .map(|sample| semantics_tag(sample.weight.semantics).to_string())
                .unwrap_or_else(|| "UNKNOWN".to_string()),
            weight_is_exact: true,
            period_is_declared: false,
            denominator: "TOTAL_WEIGHT".to_string(),
            denominator_value: 0.0,
            weight_is_conserved: false,
            completeness_note: None,
            refusals,
            hotspots: Vec::new(),
            frames: Vec::new(),
            frame_rows_total: 0,
            identity_check: IdentityCheckRow {
                checked: 0,
                held: 0,
                violated: 0,
                subtree_violated: 0,
            },
            flame: None,
            diff: None,
            quality: quality_block(samples, stacks, &dataset_id.to_string(), profile_type),
            caveats: cited_caveats(),
            confidence_limit: Some(
                "PARTIAL：没有任何样本能建立可加性口径（权重单位/语义未声明或与声明的 Profile 类型不相容），本报告不含聚合数字"
                    .to_string(),
            ),
            provenance: provenance_of(dataset_id, samples, stacks),
        }
    }

    /// 建火焰图树并算两套布局。
    ///
    /// 宽度口径取自**实际落库的样本**而不是声明值：`absorb_stack` 内部用 domain 的
    /// `may_sum_with` 逐条裁决，口径不合的栈会被拒收并计入 `refused_stacks`——那正是
    /// 要出现在报告里的数字。
    fn build_flame(
        &self,
        samples: &[Sample],
        by_id: &BTreeMap<String, &Stack>,
        profile_type: ProfileType,
        dataset_id: DatasetId,
        options: &CpuAnalyzeOptions,
    ) -> Option<FlameBuild> {
        let first = samples.first()?;
        let unit = first.weight.unit;
        let semantics = first.weight.semantics;
        let basis = if unit == WeightUnit::Unknown && semantics == WeightSemantics::Unknown {
            // §7.1：只有计数、没有可布局的宽度时宁可不出宽度图，也不拿节点数冒充宽度
            WeightBasis::CountOnly
        } else {
            WeightBasis::Aggregated { unit, semantics }
        };
        let mut builder =
            FlameTreeBuilder::new(first.recording_id, profile_type, basis, unit, semantics);
        for sample in samples {
            let Some(stack) = stack_of(sample, by_id) else {
                continue;
            };
            let _ = builder.absorb_stack(stack, Some(&sample.weight));
        }
        let dataset = FlameGraphDataset::from_builder(builder, dataset_id.to_string());
        let width = options.canvas_width_px.max(1.0);
        let viewport =
            Layout::compute(&dataset.tree, &dataset.basis, LayoutOptions::new(width)).ok()?;
        let export = Layout::compute(
            &dataset.tree,
            &dataset.basis,
            LayoutOptions::new(width).without_pixel_aggregation(),
        )
        .ok()?;
        Some(FlameBuild {
            dataset,
            viewport,
            export,
        })
    }

    /// 差分（WP-P4-009 / WP-P4-012 的出口面）。
    ///
    /// 三种模式的差别不是「算不同的数」，而是**能不能拿到第二个 Profile**：
    ///
    /// - `baseline`：另一个数据集，可取回 → 走完整差分；
    /// - `window`：需要逐样本时刻，而 collapsed 导出物不带时刻（样本时间戳落的是
    ///   未知值），按未知时刻切窗等于伪造分母 → 只出结论；
    /// - `version`：需要既有版本的行快照，而 `EntityStore::put` 是整行替换、重导入走
    ///   新 Dataset 而非原地覆盖（JPA-07-005 §13.3），旧版本行已不在库里 → 只出结论。
    ///
    /// 「只出结论」不是偷懒的降级：§12.3 对拿不到可比前提的对比本来就要求
    /// 「只给结论与差异轴清单」，这里复用的正是同一条闸，而不是另写一套拒绝逻辑。
    fn diff(
        &self,
        mode: DiffMode,
        dataset_id: DatasetId,
        options: &CpuAnalyzeOptions,
        candidate: Option<&FlameBuild>,
        profile_type: ProfileType,
    ) -> Result<DiffSummary, JpaError> {
        let baseline_id = match mode {
            DiffMode::Window => {
                return Ok(unreachable_diff(
                    mode,
                    "时间窗差分需要逐样本时刻；collapsed 导出物不带时刻，按未知时刻切窗等于伪造分母",
                ));
            }
            DiffMode::Version => {
                return Ok(unreachable_diff(
                    mode,
                    "版本差分需要既有版本的样本快照；本存储层重导入走新 Dataset 而非原地覆盖（JPA-07-005 §13.3），旧版本行已不在库中",
                ))
            }
            DiffMode::Baseline => options.baseline.ok_or_else(|| {
                JpaError::invalid_input("--diff baseline 需要 --baseline <DATASET_ID> 指定基线数据集")
                    .with_operation("cpu.analyze.diff")
                    .with_module("jpa-application")
            })?,
        };
        // 基线侧的口径从哪来：同一个数据集比自己时不重读——声明是调用方针对本次分析
        // 给出的，基线侧没有第二条声明可用；重读只会拿到没补齐口径的副本，于是必然 Δ=0
        // 的对比会因为「基线无法布局」而出不来数字。直接复用候选建树，
        // Δ 恒为 0 就成了由数据身份而不是由代码约定保证的结论。
        let self_diff = baseline_id == dataset_id;
        let (baseline_type, baseline_store): (ProfileType, Option<FlameBuild>) = if self_diff {
            (profile_type, None)
        } else {
            let (samples, stacks) = self.rows(baseline_id)?;
            if samples.is_empty() {
                return Err(self.no_rows(
                    baseline_id,
                    "cpu.analyze.diff",
                    "基线侧没有可比的 Profile 样本",
                ));
            }
            let by_id: BTreeMap<String, &Stack> = stacks
                .iter()
                .map(|stack| (stack.stack_id.to_string(), stack))
                .collect();
            // 基线的 Profile 类型只能由它自己落库的 sample_type 说话，不能从候选的声明借：
            // 一个 `--profile-type cpu` 就能把墙上时间基线改判成 CPU，正是 §13.4 第 1 条禁止的事。
            let inferred = infer_profile_type(&samples);
            // 建不出树（基线没声明权重口径）不能反过来谎报它的类型：可比性得照类型判，
            // 「能不能布局」只决定最后出不出数字。
            (
                inferred,
                self.build_flame(&samples, &by_id, inferred, baseline_id, options),
            )
        };
        let baseline_build = if self_diff {
            candidate
        } else {
            baseline_store.as_ref()
        };
        let assessment = comparability(profile_type, baseline_type, dataset_id, baseline_id);
        let mut out = summary_of(&assessment);
        out.mode = mode.tag().to_string();
        if !assessment.allows_numbers() {
            out.rejected =
                Some("可比性判定为 NOT_COMPARABLE：按 §12.3 只输出结论与差异轴清单".to_string());
            return Ok(out);
        }
        let Some(candidate) = candidate else {
            out.rejected = Some("候选数据集无可布局的宽度口径，差分不出数字".to_string());
            return Ok(out);
        };
        let Some(baseline) = baseline_build else {
            out.rejected = Some("基线数据集无可布局的宽度口径，差分不出数字".to_string());
            return Ok(out);
        };
        let normalization = assessment.requires_declared_normalization().then(|| {
            Normalization::declared(
                NormalizationStrategy::SamplingDuration,
                candidate.dataset.tree.root_total().max(1.0),
                "候选侧聚合总权重（collapsed 无逐样本时刻，给不出真实采样时长，分母按候选总量折算）",
            )
        });
        match diff::compare(
            assessment,
            normalization,
            &baseline.dataset,
            &candidate.dataset,
            ProfileMetric::TotalWeight,
            MatchPolicy::ExactMethod,
        ) {
            Ok(outcome) => {
                fill_diff(&mut out, &outcome);
                if let Some(path) = &options.flame_svg {
                    let path = with_infix(path, "diff");
                    emit(
                        &mut out.exported,
                        &path,
                        &svg::to_diff_svg(&outcome, &candidate.dataset, &candidate.export),
                    );
                }
                if let Some(path) = &options.flame_json {
                    let path = with_infix(path, "baseline");
                    emit(
                        &mut out.exported,
                        &path,
                        &json::to_json(&baseline.dataset, Some(&baseline.export)),
                    );
                }
                out.notes.push(format!(
                    "基线数据集 {baseline_id} 的火焰图统计：节点 {}，根 Total {}",
                    baseline.dataset.tree.node_count(),
                    trim(baseline.dataset.tree.root_total())
                ));
            }
            Err(rejection) => {
                // 可比性放行后仍可能被第二道闸拒（两侧口径不一致 / 某侧无宽度 /
                // 指标无取值）：一律只回填结论，不回填任何差分数字
                out.rejected = Some(rejection.explanation());
                out.notes
                    .push("差分被拒不影响两侧各自的数字，只有「差」这一列没有".to_string());
            }
        }
        Ok(out)
    }
}

/// 按样本的栈引用取栈。
fn stack_of<'a>(sample: &Sample, by_id: &'a BTreeMap<String, &Stack>) -> Option<&'a Stack> {
    by_id.get(&sample.stack_reference?.to_string()).copied()
}

/// 写一次导出，成功记录路径，失败写进披露项。
fn emit(sink: &mut Vec<String>, path: &Path, content: &str) {
    match write_export(path, content) {
        Ok(line) => sink.push(line),
        Err(error) => sink.push(format!("{} 导出失败：{error}", path.display())),
    }
}

/// 一轴的报告化。
fn axis_table(table: &TopN, aggregation: &Aggregation) -> AxisTable {
    AxisTable {
        axis: screaming(&format!("{:?}", table.axis)),
        title: table.axis.label().to_string(),
        rank: table.rank.label().to_string(),
        metric: metric_name(table.metric),
        denominator: table.denominator,
        basis: table.basis.clone(),
        candidates: table.candidates,
        truncated: table.truncated,
        partial: table.partial || aggregation.is_degraded(),
        entries: table
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| hotspot_row(index, entry))
            .collect(),
        refusals: refusal_rows(table.refusals.clone()),
        lines: table.lines(),
        disclosure: table.disclosure.to_string(),
    }
}

/// 一条热点的行化。
fn hotspot_row(index: usize, entry: &Entry) -> HotspotRow {
    HotspotRow {
        ordinal: index + 1,
        label: entry.label.clone(),
        value: entry.value.get(),
        self_weight: entry.self_weight,
        total_weight: entry.total_weight,
        self_count: entry.self_count,
        total_count: entry.total_count,
        share: entry.share_text(),
        inclusive_share: entry.inclusive_share.text(),
        cross_share: entry.cross_share.text(),
        identity: entry.identity.map(|kind| screaming(&format!("{kind:?}"))),
        is_attributable: entry.is_attributable,
        folded_keys: entry.folded_keys,
        depth: entry.depth,
        weight_is_exact: entry.weight_is_exact,
        caveat: entry.caveat().to_string(),
    }
}

/// 一行 Self/Total。
fn frame_row(row: &FrameMetrics) -> FrameRow {
    let (weight_metric, count_metric) = row.weight.metric_pair();
    FrameRow {
        frame: row.key.display().to_string(),
        identity: screaming(&format!("{:?}", row.key.identity())),
        derived_class: row.key.derived_class().map(str::to_string),
        self_weight: row.self_weight,
        total_weight: row.total_weight,
        self_count: row.self_count,
        total_count: row.total_count,
        self_share: row.weight.self_share.text(),
        total_share: row.weight.total_share.text(),
        metrics: [metric_name(weight_metric), metric_name(count_metric)],
        caveats: [
            weight_metric.caveat().to_string(),
            count_metric.caveat().to_string(),
        ],
        weight_is_exact: row.weight_is_exact,
        contradictory: row.is_contradictory(),
    }
}

/// §9.4 指标的机器名（复用 visualization 的展示映射，本层不再写第三份）。
fn metric_name(metric: ProfileMetric) -> String {
    diff::metric_tag(metric).to_string()
}

/// 拒绝账面：原因 + 说明 + 条数。
fn refusal_rows(entries: Vec<(Refusal, u64)>) -> Vec<(String, String, u64)> {
    entries
        .into_iter()
        .map(|(reason, count)| {
            (
                screaming(&format!("{reason:?}")),
                reason.explanation().to_string(),
                count,
            )
        })
        .collect()
}

/// 置信度上限话术：说清「少了什么」，而不是给一个分数。
fn confidence_limit_of(
    aggregation: &Aggregation,
    refusals: &[(String, String, u64)],
    without_stack: usize,
) -> String {
    let mut parts = Vec::new();
    let refused: u64 = refusals.iter().map(|(_, _, count)| *count).sum();
    if refused > 0 {
        parts.push(format!("{refused} 条样本被可加性判据拒绝，未进入合计"));
    }
    if let Some(note) = aggregation.completeness_note() {
        parts.push(note);
    }
    if without_stack > 0 {
        parts.push(format!(
            "{without_stack} 条样本没有可用的栈引用，不计入调用树与火焰图"
        ));
    }
    if aggregation.is_degraded() {
        parts.push("键预算已用满，逐帧明细仅供排序参考".to_string());
    }
    parts.join("；")
}

/// 数据集的来源追溯（§19.1「来源追溯」的最小形态：说得出数字从哪些行来）。
fn provenance_of(dataset_id: DatasetId, samples: &[Sample], stacks: &[Stack]) -> Vec<String> {
    let mut out = vec![
        "读自 profile_sample_index / stack_trace 的 dataset_id 提升列（WP-P4-001 写入）"
            .to_string(),
    ];
    out.push(format!("数据集 {dataset_id}"));
    if let Some(sample) = samples.first() {
        out.push(format!(
            "Recording {} · 权重 {} {} / 语义 {}",
            sample.recording_id,
            trim(sample.weight.value),
            unit_tag(sample.weight.unit),
            semantics_tag(sample.weight.semantics)
        ));
        out.push(format!(
            "原始事件类型 {}（§5.5 保留项，可退回采集器声明）",
            sample.original_event_type
        ));
    }
    out.push(format!(
        "样本 {} 条 / 栈 {} 条",
        samples.len(),
        stacks.len()
    ));
    out
}

/// 报告引用到的 §9.4 注意事项原文。
fn cited_caveats() -> Vec<(String, String)> {
    [
        ProfileMetric::SampleCount,
        ProfileMetric::SelfSampleCount,
        ProfileMetric::TotalSampleCount,
        ProfileMetric::SelfWeight,
        ProfileMetric::TotalWeight,
    ]
    .into_iter()
    .map(|metric| (metric_name(metric), metric.caveat().to_string()))
    .collect()
}

/// 数据集内出现的 Recording（升序去重，保证两次运行逐字节相同）。
fn recordings_of(samples: &[Sample]) -> Vec<String> {
    let mut ids: Vec<String> = samples
        .iter()
        .map(|sample| sample.recording_id.to_string())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// 从样本读回 Profile 类型（只用于没有声明入口的场合，如 `quality`）。
///
/// 这不是猜类型：`sample_type` 是解析层按采集器标记写下的字段，本函数只是把它读
/// 回来。取多数派，平票时取 `Unknown`——「猜错」比「不猜」更糟，因为类型会影响
/// 权重语义的一致性检查方向。
#[must_use]
pub fn infer_profile_type(samples: &[Sample]) -> ProfileType {
    use jpa_domain::profile::SampleType;
    let mut cpu = 0u32;
    let mut wall = 0u32;
    let mut alloc = 0u32;
    let mut lock = 0u32;
    for sample in samples {
        match sample.sample_type {
            SampleType::CpuSample => cpu += 1,
            SampleType::WallClockSample => wall += 1,
            SampleType::AllocationSample => alloc += 1,
            SampleType::LockContentionSample => lock += 1,
            _ => {}
        }
    }
    let best = cpu.max(wall).max(alloc).max(lock);
    if best == 0 {
        return ProfileType::Unknown;
    }
    let tied: Vec<ProfileType> = [
        (cpu, ProfileType::CpuSampling),
        (wall, ProfileType::WallClockSampling),
        (alloc, ProfileType::AllocationSampling),
        (lock, ProfileType::LockContentionSampling),
    ]
    .into_iter()
    .filter(|(count, _)| *count == best)
    .map(|(_, kind)| kind)
    .collect();
    if tied.len() == 1 {
        tied[0]
    } else {
        ProfileType::Unknown
    }
}

/// 质量摘要块。
fn quality_block(
    samples: &[Sample],
    stacks: &[Stack],
    subject: &str,
    profile_type: ProfileType,
) -> QualityBlock {
    let input = QualityInput::new(subject, samples, stacks).with_profile_type(profile_type);
    let assessment = quality::assess(&input);
    block_of(&assessment, &quality::observe(&input))
}

/// 把 `Assessment` 摊成可序列化结构（观测量逐字段列出，不让上层再猜）。
fn block_of(assessment: &Assessment, seen: &Observations) -> QualityBlock {
    QualityBlock {
        detector_version: quality::DETECTOR_VERSION.to_string(),
        complete: assessment.complete,
        max_severity: assessment.max_severity().label().to_string(),
        findings: assessment
            .findings
            .iter()
            .map(|finding| QualityFindingRow {
                category: screaming(&format!("{:?}", finding.category)),
                dimension: screaming(&format!("{:?}", finding.dimension)),
                severity: finding.severity.label().to_string(),
                affected: finding.affected,
                total: finding.total,
                detail: finding.detail.clone(),
            })
            .collect(),
        observations: observations_of(seen),
        unmappable: assessment.unmappable_findings(),
        summary: assessment.summary.clone(),
    }
}

/// 原始观测量的机器名清单（与 `quality::Observations` 字段一一对应）。
fn observations_of(seen: &Observations) -> Vec<(String, u64)> {
    vec![
        ("SAMPLES", seen.samples),
        ("STACKS", seen.stacks),
        ("INVALID_WEIGHTS", seen.invalid_weights),
        ("NON_FINITE_WEIGHTS", seen.non_finite_weights),
        ("NEGATIVE_WEIGHTS", seen.negative_weights),
        ("TYPE_INCOMPATIBLE_WEIGHTS", seen.type_incompatible_weights),
        ("SUMMABLE_GROUPS", seen.summable_groups),
        ("UNATTRIBUTED_SAMPLES", seen.unattributed_samples),
        ("SAMPLES_WITHOUT_STACK", seen.samples_without_stack),
        ("DANGLING_STACK_REFERENCES", seen.dangling_stack_references),
        ("INCONSISTENT_STACK_COUNTS", seen.inconsistent_stack_counts),
        ("STACKS_MISSING_REASON", seen.stacks_missing_reason),
        ("STACKS_MISSING_ORIGIN", seen.stacks_missing_origin),
        ("TRUNCATED_STACKS", seen.truncated_stacks),
        ("UNRESOLVED_FRAMES", seen.unresolved_frames),
        ("PARTIALLY_RESOLVED_FRAMES", seen.partially_resolved_frames),
        ("ORDER_INVERSIONS", seen.order_inversions),
        ("INVALID_SAMPLE_INTERVALS", seen.invalid_sample_intervals),
        ("INFERRED_FRAMES", seen.inferred_frames),
        ("UNADMISSIBLE_IDENTITIES", seen.unadmissible_identities),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect()
}

/// 由两侧可观测事实搭一次可比性判定。
///
/// 纪律在这里：**没查到证据的轴一律往严推**，不给 `Comparable`。collapsed 导出物里
/// 能观测到的只有 Profile 类型与 Recording 身份；CPU 架构 / JDK 版本 / JVM 参数 /
/// 负载 / 采样频率 / 采集器 / 采样窗口 / 符号能力八项一条证据都没有。把「没证据」
/// 写成「没差异」，正是 §12.3 明确禁止的假可比结论。
fn comparability(
    candidate: ProfileType,
    baseline: ProfileType,
    candidate_id: DatasetId,
    baseline_id: DatasetId,
) -> ComparabilityAssessment {
    if candidate_id == baseline_id {
        // 同一个数据集比自己：两侧是同一批行，环境元数据不可能不同——这是「已逐轴
        // 核实」而不是「没证据」。不短路的话，Δ=0 的平凡差分会被当成不可比而拒绝出
        // 数字，与 golden GD-P13 的 `self → COMPARABLE, delta_total: 0` 相左。
        let mut assessment = ComparabilityAssessment::verified_comparable();
        assessment.notes.push(format!(
            "基线与候选是同一个数据集 {candidate_id}：差异只能来自治理口径，Δ 恒为 0"
        ));
        return assessment;
    }
    let mut differing = vec![
        ComparisonDimension::CpuArchitecture,
        ComparisonDimension::CpuCapacity,
        ComparisonDimension::JdkVersion,
        ComparisonDimension::JvmParameters,
        ComparisonDimension::Workload,
        ComparisonDimension::SamplingFrequency,
        ComparisonDimension::Collector,
        ComparisonDimension::SamplingWindow,
        ComparisonDimension::SymbolizationCapability,
    ];
    if candidate != baseline {
        differing.push(ComparisonDimension::ProfileType);
    }
    // 两个数据集必然来自两次独立采集：窗口与负载不可能已核实相同
    differing.push(ComparisonDimension::ApplicationVersion);
    let mut assessment = ComparabilityAssessment::from_differences(&differing);
    assessment.notes.push(
        "差异轴来自「未核实」而非「已观测到不同」：collapsed 导出物不携带采集环境元数据\
         （JPA-02-003 §13.3 的 CPU / JDK / JVM 参数 / 负载字段全部缺失），按 §12.3 取最严档处理"
            .to_string(),
    );
    assessment
}

/// 可比性判定的报告形态。
fn summary_of(assessment: &ComparabilityAssessment) -> DiffSummary {
    DiffSummary {
        mode: String::new(),
        verdict: assessment.verdict.tag().to_string(),
        differing: assessment
            .differing
            .iter()
            .map(|axis| axis.label().to_string())
            .collect(),
        explanation: assessment.explain(),
        requires_normalization: assessment.requires_declared_normalization(),
        rejected: None,
        nodes: 0,
        bands: Vec::new(),
        confidence: None,
        caveat: ProfileMetric::TotalWeight.caveat().to_string(),
        top: Vec::new(),
        notes: assessment.notes.clone(),
        exported: Vec::new(),
    }
}

/// 拿不到第二个 Profile 时的结论（只有结论，没有数字）。
fn unreachable_diff(mode: DiffMode, reason: &str) -> DiffSummary {
    let mut out = summary_of(&ComparabilityAssessment::from_differences(&[
        ComparisonDimension::SamplingWindow,
    ]));
    out.mode = mode.tag().to_string();
    out.rejected = Some(reason.to_string());
    out.notes.push(
        "本模式按 §12.3 只输出结论；要拿到差分数字，请对两个已导入的数据集用 \
         --diff baseline --baseline <DATASET_ID>"
            .to_string(),
    );
    out
}

/// 把差分产物填进报告结构。
fn fill_diff(out: &mut DiffSummary, outcome: &DiffOutcome) {
    out.nodes = outcome.nodes.len();
    out.bands = DiffBand::ALL
        .iter()
        .enumerate()
        .map(|(index, band)| {
            (
                diff::BAND_LABELS[index].to_string(),
                outcome.band_counts[diff::band_index(*band)],
            )
        })
        .filter(|(_, count)| *count > 0)
        .collect();
    out.confidence = Some(outcome.confidence.tag().to_string());
    out.caveat = outcome.caveat.to_string();
    let mut ranked: Vec<&diff::DiffNode> = outcome.nodes.iter().collect();
    ranked.sort_by(|a, b| {
        magnitude(b)
            .total_cmp(&magnitude(a))
            .then_with(|| a.label.cmp(&b.label))
    });
    out.top = ranked
        .iter()
        .take(DETAIL_LIMIT)
        .map(|node| {
            let band = DiffBand::ALL
                .iter()
                .position(|band| *band == node.band)
                .map_or("?", |index| diff::BAND_LABELS[index]);
            format!(
                "{} {} → {} [{}] Δ {}",
                node.label,
                node.baseline.map_or("—".to_string(), trim),
                node.candidate.map_or("—".to_string(), trim),
                band,
                node.normalized_delta
                    .or_else(|| node.delta())
                    .map_or_else(|| "n/a".to_string(), trim),
            )
        })
        .collect();
    for (key, value) in outcome.disclosure() {
        out.notes.push(format!("{key}: {value}"));
    }
}

/// 排序用的变化幅度（无值即 0，不猜方向）。
fn magnitude(node: &diff::DiffNode) -> f64 {
    node.normalized_delta
        .or_else(|| node.delta())
        .filter(|value| value.is_finite())
        .unwrap_or(0.0)
        .abs()
}

/// 写导出文件，返回可打印的落盘说明。
fn write_export(path: &Path, content: &str) -> Result<String, String> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|error| format!("创建目录失败: {error}"))?;
    }
    std::fs::write(path, content).map_err(|error| format!("写入失败: {error}"))?;
    Ok(path.display().to_string())
}

/// 给导出文件名加中缀（`flame.svg` → `flame.diff.svg`），避免两侧互相覆盖。
fn with_infix(path: &Path, infix: &str) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|text| text.to_string_lossy().to_string())
        .unwrap_or_else(|| "flame".to_string());
    let name = match path.extension() {
        Some(ext) => format!("{stem}.{infix}.{}", ext.to_string_lossy()),
        None => format!("{stem}.{infix}"),
    };
    path.with_file_name(name)
}

/// PascalCase 变体名 → SCREAMING_SNAKE。
///
/// 本层需要机器可读标签，而 `analysis-cpu` 的几个枚举只提供 `explanation()` /
/// `label()` 这类人读话术。用一次通用的名称转换而不是在应用层再抄一张变体表：
/// 变体增删时这里不会悄悄漏项（`{:?}` 会跟着变），而抄表会。
fn screaming(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 4);
    for ch in text.chars() {
        if ch.is_uppercase() && !out.is_empty() {
            out.push('_');
        }
        out.extend(ch.to_uppercase());
    }
    out
}
