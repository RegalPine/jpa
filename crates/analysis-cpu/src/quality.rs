//! Profile 质量检测（WP-P4-003，JPA-02-003 §16）。
//!
//! # 本层只做「解析侧可判定」的四维
//!
//! §16.1 列了八个 Profile 质量维度，但其中若干项**不可能由单条记录自证**——
//! 例如「估算是否准确」需要与真实耗时对照、「跨轮次是否一致」需要另一份数据。
//! 本模块只实现**输入数据自身即可判定**的四类：
//!
//! | 类别 | 判据（全部来自 domain，本层不复写） | 落到的 §16.1 维度 |
//! |---|---|---|
//! | 丢样 | [`SamplingLoss::has_signal`] + 四项原始值 | `SAMPLING_LOSS` |
//! | 时间异常 | `ProfileSession::time_range_is_valid` / `time_range_is_indeterminate` / `SampleInterval::is_valid` / [`SamplingInterval::declared_differs_from_actual`] | `TIMESTAMP_QUALITY` |
//! | 栈缺失 | [`Stack::counts_are_consistent`] / [`Stack::reason_is_recorded`] / [`Stack::origins_are_marked`] + 样本栈引用可解析性 | `STACK_COMPLETENESS` / `COMPLETENESS` |
//! | 权重异常 | [`SampleWeight::is_valid`] / [`SampleWeight::is_consistent_with`] + 有限性与非负 + 可加组数 | `WEIGHT_RELIABILITY` |
//!
//! 顺带记录（因为 [`QualitySummary`] 有对应字段，缺了就是丢信息）：符号解析、
//! 线程归属、环境元数据三项。
//!
//! # 只记录观测值，不打分
//!
//! [`QualitySummary`] 的字段全是「观测到的数量或 `None`」，本模块**不产生任何
//! 质量分数**：`profile.rs:1554` 的注释写明「只记录各维度的观测值，不打分、不做
//! 加权平均——聚合评分属 WP-P2-012」。同理，[`Finding::severity`] 用的是
//! [`jpa_kernel::Severity`]（问题影响档位，§21.4 要求的字段），不是加权评分，
//! 且每条的定级理由都写在构造点的注释里，可被逐条反驳。
//!
//! # 三套枚举的关系（不得混用）
//!
//! [`Finding`] 的主键是 [`ProfileQualityDimension`]（§16.1 领域投影，九个取值）。
//! 需要产出 §21.4 的 [`QualityAssessment`] 时才经
//! [`ProfileQualityDimension::maps_to`] 转成 [`jpa_domain::quality::QualityDimension`]，
//! 而 `maps_to` 返回 `None` 的三维（符号解析、线程归属、权重可靠性）在 §21.2
//! **没有同名轴**——这三条就只以 finding 形式存在，不强行编一个统一模型维度。
//! [`Assessment::assessments`] 对此显式返回跳过条数，供报告披露。

use jpa_domain::ids::QualityAssessmentId;
use jpa_domain::profile::{
    Frame, ProfileSession, ProfileType, QualitySummary, Recording, Sample, SamplingInterval,
    SamplingLoss, Stack, StackStatus, SymbolizationStatus, ThreadAttribution,
};
use jpa_domain::quality::{
    ProfileQualityDimension, QualityAssessment, QualityDimension, QualityIssue, QualityReport,
};
use jpa_domain::relation::{EntityRef, EntityType};
use jpa_kernel::{DataSize, QualityState, Severity, Timestamp, VersionComponent, VersionInfo};

/// 本模块的检测器版本（写进 §21.4 的「评估算法版本」，跨轮可比对）。
pub const DETECTOR_VERSION: &str = "p4-wp-p4-003-r1";

/// 本层实现的四个检测类别（供测试与报告穷举，非 §16.1 的完整集合）。
pub const CATEGORIES: [Category; 4] = [
    Category::SamplingLoss,
    Category::TimeAnomaly,
    Category::StackGap,
    Category::WeightAnomaly,
];

/// 四个检测类别（与计划 §Stage 2.3 的四维一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    /// 丢样
    SamplingLoss,
    /// 时间异常（区间倒挂、采样间隔口径冲突、样本顺序倒挂）
    TimeAnomaly,
    /// 栈缺失（无栈引用、引用悬空、计数与内容漂移、截断无原因）
    StackGap,
    /// 权重异常（单位/语义未声明、非有限、负值、与类型不相容、不可加组数 > 1）
    WeightAnomaly,
    /// 顺带记录项（不属于四维检测，但 [`QualitySummary`] 有对应字段：
    /// 符号解析、线程归属、环境元数据）。单列一类而不是塞进四维，
    /// 否则「四维全空」会被元数据缺失污染，测试也分不清报警来源。
    SideRecord,
}

impl Category {
    /// 该类别的主要 §16.1 维度（一个类别可以涵盖多个维度，见 [`Finding::dimension`]）。
    #[must_use]
    pub const fn dimension(self) -> ProfileQualityDimension {
        match self {
            Category::SamplingLoss => ProfileQualityDimension::SamplingLoss,
            Category::TimeAnomaly => ProfileQualityDimension::TimestampQuality,
            Category::StackGap => ProfileQualityDimension::StackCompleteness,
            Category::WeightAnomaly => ProfileQualityDimension::WeightReliability,
            // 顺带记录项没有「主要」维度，逐条在构造点指定
            Category::SideRecord => ProfileQualityDimension::Unknown,
        }
    }
}

/// 一次检测的输入。
///
/// 全部字段都是借用：检测器不复制样本、不改变它们、也不去反查数据库。
/// 拿不到的信息留 `None`，检测器据此产出「未记录」型发现而不是假设正常。
#[derive(Debug, Clone)]
pub struct Input<'a> {
    /// 被检测对象的标识（写进 §21.4 的「数据对象」引用）
    pub subject_id: &'a str,
    /// 样本集合（顺序即调用方给的顺序，见「样本顺序倒挂」一条的口径声明）
    pub samples: &'a [Sample],
    /// 栈集合（可以与样本不同源，例如只给了被引用的那些栈）
    pub stacks: &'a [Stack],
    /// Recording（§5.3 九项的完整性检查需要）
    pub recording: Option<&'a Recording>,
    /// Profile Session（§18.2-1 的时间区间检查需要）
    pub session: Option<&'a ProfileSession>,
    /// 采集器报告的丢样信息
    pub sampling_loss: Option<&'a SamplingLoss>,
    /// 声明的采样间隔（§6.4 口径一）
    pub declared_interval: Option<&'a SamplingInterval>,
    /// 实测的采样间隔（§6.4 口径二）
    pub actual_interval: Option<&'a SamplingInterval>,
    /// 声明的 Profile 类型：`Sample` 自身不带该字段，必须由调用方给出
    pub profile_type: ProfileType,
    /// 数据体量（本层不做 IO，只能由调用方告知）
    pub data_size: Option<DataSize>,
}

impl<'a> Input<'a> {
    /// 以样本 + 栈构造最小输入（其余项 `None`，即「未记录」）。
    #[must_use]
    pub fn new(subject_id: &'a str, samples: &'a [Sample], stacks: &'a [Stack]) -> Self {
        Self {
            subject_id,
            samples,
            stacks,
            recording: None,
            session: None,
            sampling_loss: None,
            declared_interval: None,
            actual_interval: None,
            profile_type: ProfileType::Unknown,
            data_size: None,
        }
    }

    /// 声明 Profile 类型。
    #[must_use]
    pub fn with_profile_type(mut self, profile_type: ProfileType) -> Self {
        self.profile_type = profile_type;
        self
    }

    /// 附上 Recording。
    #[must_use]
    pub fn with_recording(mut self, recording: &'a Recording) -> Self {
        self.recording = Some(recording);
        self
    }

    /// 附上 Session。
    #[must_use]
    pub fn with_session(mut self, session: &'a ProfileSession) -> Self {
        self.session = Some(session);
        self
    }

    /// 附上采集器报告的丢样信息。
    #[must_use]
    pub fn with_sampling_loss(mut self, loss: &'a SamplingLoss) -> Self {
        self.sampling_loss = Some(loss);
        self
    }

    /// 附上声明/实测采样间隔（§6.4 两口径并存）。
    #[must_use]
    pub fn with_intervals(
        mut self,
        declared: Option<&'a SamplingInterval>,
        actual: Option<&'a SamplingInterval>,
    ) -> Self {
        self.declared_interval = declared;
        self.actual_interval = actual;
        self
    }

    /// 数据体量。
    #[must_use]
    pub fn with_size(mut self, size: DataSize) -> Self {
        self.data_size = Some(size);
        self
    }

    /// 从数据自身推出的「评估时刻」（最大样本时刻，其次会话开始时刻）。
    ///
    /// 本 crate 是纯函数层，**不读时钟**：`Timestamp::now()` 会让同一输入两次跑出
    /// 不同结果，破坏「跨轮用例集合 diff = EQUIVALENT」的可复现口径。
    /// 推不出即 `None`，由调用方决定是否补。
    #[must_use]
    pub fn derived_assessed_at(&self) -> Option<Timestamp> {
        let mut best: Option<&Timestamp> = None;
        for sample in self.samples {
            match best {
                None => best = Some(&sample.sample_timestamp),
                Some(current) => {
                    if sample
                        .sample_timestamp
                        .compare(current, None)
                        .ordering()
                        .is_some_and(core::cmp::Ordering::is_gt)
                    {
                        best = Some(&sample.sample_timestamp);
                    }
                }
            }
        }
        best.cloned()
            .or_else(|| self.session.map(|session| session.start_time.clone()))
    }
}

/// 一条质量发现（§21.4 前四字段的领域侧形态）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// 属于四类检测中的哪一类
    pub category: Category,
    /// §16.1 维度
    pub dimension: ProfileQualityDimension,
    /// §21.3 问题类型
    pub issue: QualityIssue,
    /// 影响档位（非评分）
    pub severity: Severity,
    /// 受影响条数（`None` = 采集器没报过，不得填 0 冒充「无影响」）
    pub affected: Option<u64>,
    /// 参与判定的总条数
    pub total: u64,
    /// 观测值原文（不含「建议」类措辞，避免把判断混进观测）
    pub detail: String,
}

impl Finding {
    /// 以维度的典型 §21.3 问题建一条发现（映射表在 domain 侧，本层不复写）。
    fn of(
        category: Category,
        severity: Severity,
        affected: Option<u64>,
        total: u64,
        detail: String,
    ) -> Self {
        let dimension = category.dimension();
        Self {
            category,
            dimension,
            issue: dimension.typical_issue(),
            severity,
            affected,
            total,
            detail,
        }
    }

    /// 显式指定维度（同一类别下可能落到不同 §16.1 轴，例如「样本无栈引用」
    /// 属 `COMPLETENESS` 而「栈计数漂移」属 `STACK_COMPLETENESS`）。
    ///
    /// 问题类型仍取该维度的典型值，映射表不在此重写。
    fn at(
        category: Category,
        dimension: ProfileQualityDimension,
        severity: Severity,
        affected: Option<u64>,
        total: u64,
        detail: String,
    ) -> Self {
        Self {
            category,
            dimension,
            issue: dimension.typical_issue(),
            severity,
            affected,
            total,
            detail,
        }
    }

    /// 换掉问题类型（仅用于同一维度里典型映射不够精确的场合，理由写在调用点）。
    fn with_issue(mut self, issue: QualityIssue) -> Self {
        self.issue = issue;
        self
    }

    /// 补上 §21.4 的后三个必填字段，得到可复核的评估。
    ///
    /// 返回 `None` 表示该维度在 §21.2 没有对应轴（符号解析/线程归属/权重可靠性），
    /// 此时**保留 finding 而不硬造统一模型维度**——强行就近归类会破坏 §21.2 的
    /// 九维基数契约（`domain/src/quality.rs:310-329` 已登记该偏差）。
    pub fn to_assessment(
        &self,
        subject_id: &str,
        assessed_at: Timestamp,
        algorithm_version: &str,
    ) -> Option<QualityAssessment> {
        let dimension = self.dimension.maps_to()?;
        let subject = EntityRef::new(EntityType::Profile, self.subject_key(subject_id))?;
        let mut assessment = QualityAssessment::new(
            QualityAssessmentId::new(),
            subject,
            dimension,
            self.issue,
            self.severity,
            self.detection_method(),
            assessed_at,
            VersionInfo::new(VersionComponent::Engine, algorithm_version),
        )?;
        assessment.affected_count = self.affected;
        assessment.note = Some(self.detail.clone());
        Some(assessment)
    }

    /// 检测方法（§21.4「检测方法」必填，且必须让非作者能复现判定）。
    #[must_use]
    pub fn detection_method(&self) -> String {
        format!(
            "jpa-analysis-cpu::quality::{}/{DETECTOR_VERSION}",
            self.category_slug()
        )
    }

    fn category_slug(&self) -> &'static str {
        match self.category {
            Category::SamplingLoss => "sampling_loss",
            Category::TimeAnomaly => "time_anomaly",
            Category::StackGap => "stack_gap",
            Category::WeightAnomaly => "weight_anomaly",
            Category::SideRecord => "side_record",
        }
    }

    fn subject_key(&self, subject_id: &str) -> String {
        format!(
            "{subject_id}:{}:{}",
            self.category_slug(),
            self.dimension_label()
        )
    }

    fn dimension_label(&self) -> &'static str {
        match self.dimension {
            ProfileQualityDimension::Completeness => "COMPLETENESS",
            ProfileQualityDimension::SamplingLoss => "SAMPLING_LOSS",
            ProfileQualityDimension::StackCompleteness => "STACK_COMPLETENESS",
            ProfileQualityDimension::SymbolizationQuality => "SYMBOLIZATION_QUALITY",
            ProfileQualityDimension::TimestampQuality => "TIMESTAMP_QUALITY",
            ProfileQualityDimension::ThreadAttribution => "THREAD_ATTRIBUTION",
            ProfileQualityDimension::WeightReliability => "WEIGHT_RELIABILITY",
            ProfileQualityDimension::EnvironmentCompleteness => "ENVIRONMENT_COMPLETENESS",
            ProfileQualityDimension::Unknown => "UNKNOWN",
        }
    }
}

/// 检测过程中数出来的原始观测量（写进 [`QualitySummary`]，也供测试直接对账）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Observations {
    /// 样本条数
    pub samples: u64,
    /// 栈条数
    pub stacks: u64,
    /// 权重单位/语义不合格（[`Sample::is_well_formed`] 的第一道）
    pub invalid_weights: u64,
    /// 权重为 NaN 或 ±inf
    pub non_finite_weights: u64,
    /// 权重为负
    pub negative_weights: u64,
    /// 权重语义与声明的 Profile 类型不相容
    pub type_incompatible_weights: u64,
    /// 合格权重里出现的 (单位, 语义) 组合数；> 1 即存在不可相加的混合
    pub summable_groups: u64,
    /// 归属为 `Unattributed`/`Unknown` 的样本数
    pub unattributed_samples: u64,
    /// 没有栈引用的样本数
    pub samples_without_stack: u64,
    /// 栈引用在给定栈集合里找不到的样本数
    pub dangling_stack_references: u64,
    /// 计数与内容不一致的栈数（§18.4-1）
    pub inconsistent_stack_counts: u64,
    /// 需要截断原因却没记的栈数（§18.4-3）
    pub stacks_missing_reason: u64,
    /// 帧执行环境未标注的栈数（§5.4 注意 6）
    pub stacks_missing_origin: u64,
    /// 状态为截断的栈数
    pub truncated_stacks: u64,
    /// 符号解析失败的帧数
    pub unresolved_frames: u64,
    /// 符号部分解析的帧数
    pub partially_resolved_frames: u64,
    /// 按输入顺序相邻两样本时刻倒挂的对数
    pub order_inversions: u64,
    /// `sample_interval` 自相矛盾（终点早于起点）的样本数
    pub invalid_sample_intervals: u64,
    /// 不是直接观测的帧数（推断调用 / 未记录来源，§18.4-6）
    pub inferred_frames: u64,
    /// 身份退化到不足以参与合并的帧数（§18.1-5）
    pub unadmissible_identities: u64,
}

/// 一次检测的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct Assessment {
    /// 全部发现（按维度固定顺序排列，跨轮可复现）
    pub findings: Vec<Finding>,
    /// §16.1 八维的观测值载体
    pub summary: QualitySummary,
    /// 原始观测量
    pub observations: Observations,
    /// 是否跑完了四维检测（`false` = 输入不足以判定，摘要里的数字不可当结论用）
    pub complete: bool,
}

impl Assessment {
    /// 没有任何发现。
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.findings.is_empty()
    }

    /// 某一类下的发现。
    #[must_use]
    pub fn findings_of(&self, category: Category) -> Vec<&Finding> {
        self.findings
            .iter()
            .filter(|finding| finding.category == category)
            .collect()
    }

    /// 最高严重度（取集合中的最大者，是聚合而非阈值判断）。
    #[must_use]
    pub fn max_severity(&self) -> Severity {
        self.findings
            .iter()
            .map(|finding| finding.severity)
            .max_by_key(|severity| severity.weight())
            .unwrap_or(Severity::Info)
    }

    /// 能转成 §21.4 评估的条数（其余见 [`Self::unmappable_findings`]）。
    #[must_use]
    pub fn assessments(&self, subject_id: &str, assessed_at: &Timestamp) -> Vec<QualityAssessment> {
        self.findings
            .iter()
            .filter_map(|finding| {
                finding.to_assessment(subject_id, assessed_at.clone(), DETECTOR_VERSION)
            })
            .collect()
    }

    /// 在 §21.2 没有对应轴、因此只能以 finding 存在的条数（报告必须披露）。
    #[must_use]
    pub fn unmappable_findings(&self) -> usize {
        self.findings
            .iter()
            .filter(|finding| finding.dimension.maps_to().is_none())
            .count()
    }

    /// 统一模型侧的分组汇总（只分组计数，不加权，§4.3 禁算法）。
    #[must_use]
    pub fn report(&self, subject_id: &str, assessed_at: &Timestamp) -> QualityReport {
        QualityReport::from_assessments(&self.assessments(subject_id, assessed_at))
    }
}

/// 跑完四维检测并组装摘要。
#[must_use]
pub fn assess(input: &Input<'_>) -> Assessment {
    let observations = observe(input);
    let mut findings = Vec::new();
    findings.extend(check_sampling_loss(input, &observations));
    findings.extend(check_time(input, &observations));
    findings.extend(check_stacks(input, &observations));
    findings.extend(check_weights(input, &observations));
    findings.extend(check_side_observations(input, &observations));
    // 固定顺序：类别 → 维度 → 文案，保证同一输入两次产出逐字节相同
    findings.sort_by(|left, right| {
        (left.category as u8, left.dimension_label(), &left.detail).cmp(&(
            right.category as u8,
            right.dimension_label(),
            &right.detail,
        ))
    });
    let complete = observations.samples > 0;
    Assessment {
        summary: summarize(input, &observations),
        findings,
        observations,
        complete,
    }
}

/// 第一遍扫描：只数观测值，不做任何判定。
///
/// 分开写是因为判定阶段的每条发现都要引用「受影响数 / 总数」，
/// 若边扫边判，同一条数据会在两个分支里被数两次。
#[must_use]
pub fn observe(input: &Input<'_>) -> Observations {
    let mut out = Observations {
        samples: input.samples.len() as u64,
        stacks: input.stacks.len() as u64,
        ..Observations::default()
    };
    let mut previous: Option<&Timestamp> = None;
    for sample in input.samples {
        if !sample.weight.is_valid() {
            out.invalid_weights += 1;
        }
        if !sample.weight.value.is_finite() {
            out.non_finite_weights += 1;
        }
        if sample.weight.value.is_finite() && sample.weight.value < 0.0 {
            out.negative_weights += 1;
        }
        if sample.weight.is_valid() && !sample.weight.is_consistent_with(input.profile_type) {
            out.type_incompatible_weights += 1;
        }
        if matches!(
            sample.attribution,
            ThreadAttribution::Unattributed | ThreadAttribution::Unknown
        ) {
            out.unattributed_samples += 1;
        }
        match &sample.stack_reference {
            None => out.samples_without_stack += 1,
            Some(stack_id) => {
                if !input.stacks.iter().any(|stack| stack.stack_id == *stack_id) {
                    out.dangling_stack_references += 1;
                }
            }
        }
        if let Some(interval) = &sample.sample_interval {
            if !interval.is_valid() {
                out.invalid_sample_intervals += 1;
            }
        }
        // 样本顺序：只在「可判定为 prev > next」时计数，钟域不可比的不算倒挂
        if let Some(before) = previous {
            if before
                .compare(&sample.sample_timestamp, None)
                .ordering()
                .is_some_and(core::cmp::Ordering::is_gt)
            {
                out.order_inversions += 1;
            }
        }
        previous = Some(&sample.sample_timestamp);
    }
    for stack in input.stacks {
        if !stack.counts_are_consistent() {
            out.inconsistent_stack_counts += 1;
        }
        if !stack.reason_is_recorded() {
            out.stacks_missing_reason += 1;
        }
        if !stack.origins_are_marked() {
            out.stacks_missing_origin += 1;
        }
        if stack.stack_status == StackStatus::Truncated {
            out.truncated_stacks += 1;
        }
        for frame in &stack.frames {
            match frame.symbolization_status {
                SymbolizationStatus::Failed => out.unresolved_frames += 1,
                SymbolizationStatus::Partial => out.partially_resolved_frames += 1,
                _ => {}
            }
            if provenance_is_inferred(frame) {
                out.inferred_frames += 1;
            }
            if !frame.identity_is_admissible() {
                out.unadmissible_identities += 1;
            }
        }
    }
    out.summable_groups = summable_groups(input).len() as u64;
    out
}

/// 合格权重的 `(单位, 语义)` 组合，按标签排序保证确定性。
fn summable_groups(input: &Input<'_>) -> Vec<String> {
    let mut groups: Vec<String> = Vec::new();
    for sample in input.samples {
        if !sample.weight.is_valid() {
            continue;
        }
        let key = format!("{:?}/{:?}", sample.weight.unit, sample.weight.semantics);
        if !groups.contains(&key) {
            groups.push(key);
        }
    }
    groups.sort();
    groups
}

/// 类别 1：丢样。
///
/// 采集器没报 ≠ 没丢（§16.2.1「不能默认所有采样器都能准确报告」），因此
/// 「未报告」本身就是一条发现，而不是沉默通过。
#[must_use]
pub fn check_sampling_loss(input: &Input<'_>, seen: &Observations) -> Vec<Finding> {
    let total = seen.samples;
    let Some(loss) = input.sampling_loss else {
        return vec![lost(
            Severity::Info,
            None,
            total,
            "采集器未报告丢样信息，无法判断是否存在样本丢失（不默认无丢样）".to_string(),
        )];
    };
    if !loss.has_signal() {
        return vec![lost(
            Severity::Info,
            None,
            total,
            "丢样记录存在但四项全空，等价于未报告".to_string(),
        )];
    }
    let mut out = Vec::new();
    if let Some(lost_count) = loss.lost_count {
        if lost_count > 0 {
            // 有确数即可定档；比例未知时保守取 Medium 而不是按比例折算（那是评分）
            let severity = match loss.lost_ratio {
                None => Severity::Medium,
                Some(ratio) if ratio >= 1.0 => Severity::Critical,
                Some(ratio) if ratio >= 0.5 => Severity::High,
                Some(ratio) if ratio > 0.1 => Severity::Medium,
                Some(_) => Severity::Low,
            };
            let mut detail = format!(
                "采集器报告丢失 {lost_count} 个样本（{}）",
                match loss.lost_ratio {
                    Some(ratio) => format!("比例 {ratio:.4}"),
                    None => "比例未报告".to_string(),
                }
            );
            if let Some(reason) = &loss.reason {
                detail.push_str("；原因：");
                detail.push_str(reason);
            }
            if loss.estimable == Some(false) {
                detail.push_str("；采集器声明不可估算，故本层的合计是下界而非估计值");
            }
            out.push(lost(severity, Some(lost_count), total, detail));
        }
    } else if loss.lost_ratio.is_some() || loss.reason.is_some() {
        // 报了原因或比例却没报数量：不能反推数量（§16.2.1 第 1 项的独立性）
        out.push(lost(
            Severity::Low,
            None,
            total,
            format!(
                "报告了丢样信息但未给出数量（比例 {:?}，原因 {:?}），受影响条数按未知记录",
                loss.lost_ratio, loss.reason
            ),
        ));
    }
    out
}

fn lost(severity: Severity, affected: Option<u64>, total: u64, detail: String) -> Finding {
    Finding::of(Category::SamplingLoss, severity, affected, total, detail)
}

/// 类别 2：时间异常。
#[must_use]
pub fn check_time(input: &Input<'_>, seen: &Observations) -> Vec<Finding> {
    let mut out = Vec::new();
    let total = seen.samples;
    if let Some(session) = input.session {
        if !session.time_range_is_valid() {
            // §18.2-1 的硬约束被违反：这是数据错误，不是精度不足
            out.push(
                Finding::of(
                    Category::TimeAnomaly,
                    Severity::High,
                    Some(total),
                    total,
                    "Session 结束时间早于开始时间（§18.2-1），时间轴不可用于窗口聚合".to_string(),
                )
                .with_issue(QualityIssue::InvalidTimestamp),
            );
        } else if session.time_range_is_indeterminate() {
            // 「无法判定」与「确实倒挂」不能混为一谈：前者是钟域精度不足
            out.push(Finding::of(
                Category::TimeAnomaly,
                Severity::Medium,
                None,
                total,
                "Session 起止时间分属不可换算的钟域，区间既非有效也非无效，按未知记录".to_string(),
            ));
        }
    } else {
        out.push(Finding::of(
            Category::TimeAnomaly,
            Severity::Info,
            None,
            total,
            "缺少 Session，无法判定采集时间区间（时间窗分片需降级）".to_string(),
        ));
    }
    if seen.invalid_sample_intervals > 0 {
        out.push(
            Finding::of(
                Category::TimeAnomaly,
                Severity::Medium,
                Some(seen.invalid_sample_intervals),
                total,
                format!(
                    "{} 条样本的采样区间终点早于起点",
                    seen.invalid_sample_intervals
                ),
            )
            .with_issue(QualityIssue::InvalidTimestamp),
        );
    }
    if seen.order_inversions > 0 {
        out.push(Finding::of(
            Category::TimeAnomaly,
            Severity::Low,
            Some(seen.order_inversions),
            total.saturating_sub(1),
            format!(
                "{} 对相邻样本按输入顺序时刻倒挂；本判定的前提是调用方保持了采集顺序，\
                 collapsed 这类无逐样本时刻的输入不适用该口径",
                seen.order_inversions
            ),
        ));
    }
    if let (Some(declared), Some(actual)) = (input.declared_interval, input.actual_interval) {
        if SamplingInterval::declared_differs_from_actual(declared, actual) {
            out.push(Finding::of(
                Category::TimeAnomaly,
                Severity::Medium,
                Some(total),
                total,
                format!(
                    "声明间隔 {:?} 与实测间隔 {:?} 不同（§6.4）：按 count 估算的时长口径必须二选一并声明",
                    declared.interval, actual.interval
                ),
            ));
        }
    }
    if let (Some(frequency), Some(declared)) = (
        input
            .recording
            .and_then(|recording| recording.original_frequency_hz),
        input
            .declared_interval
            .filter(|interval| interval.kind.is_declared()),
    ) {
        if frequency > 0 {
            let expected = 1_000_000_000_i64 / frequency as i64;
            let actual = declared.interval.as_nanos();
            if actual != expected {
                out.push(Finding::of(
                    Category::TimeAnomaly,
                    Severity::Info,
                    None,
                    total,
                    format!(
                        "声明频率 {frequency} Hz 与声明间隔 {actual} ns 不是倒数关系（期望 {expected} ns），\
                         两条时间元数据互相矛盾"
                    ),
                ));
            }
        }
    }
    out
}

/// 类别 3：栈缺失与栈自洽性。
#[must_use]
pub fn check_stacks(input: &Input<'_>, seen: &Observations) -> Vec<Finding> {
    let mut out = Vec::new();
    let total = seen.samples;
    if seen.samples_without_stack > 0 {
        out.push(Finding::at(
            Category::StackGap,
            ProfileQualityDimension::Completeness,
            Severity::Medium,
            Some(seen.samples_without_stack),
            total,
            format!(
                "{} 条样本没有调用栈引用，无法参与栈聚合与火焰图建树",
                seen.samples_without_stack
            ),
        ));
    }
    if seen.dangling_stack_references > 0 {
        out.push(
            Finding::of(
                Category::StackGap,
                Severity::High,
                Some(seen.dangling_stack_references),
                total,
                format!(
                    "{} 条样本引用的栈在给定栈集合里不存在（栈通道与样本通道不同批交付）",
                    seen.dangling_stack_references
                ),
            )
            .with_issue(QualityIssue::MissingData),
        );
    }
    if seen.inconsistent_stack_counts > 0 {
        out.push(
            Finding::of(
                Category::StackGap,
                Severity::High,
                Some(seen.inconsistent_stack_counts),
                seen.stacks,
                format!(
                    "{} 条栈的 frame_count 与帧序列不一致，§18.4-1 的「顺序明确」不成立",
                    seen.inconsistent_stack_counts
                ),
            )
            .with_issue(QualityIssue::IncompleteData),
        );
    }
    if seen.stacks_missing_reason > 0 {
        out.push(Finding::of(
            Category::StackGap,
            Severity::Medium,
            Some(seen.stacks_missing_reason),
            seen.stacks,
            format!(
                "{} 条栈处于需要说明原因的状态却没记截断原因（§18.4-3）",
                seen.stacks_missing_reason
            ),
        ));
    }
    if seen.stacks_missing_origin > 0 {
        out.push(Finding::of(
            Category::StackGap,
            Severity::Info,
            Some(seen.stacks_missing_origin),
            seen.stacks,
            format!(
                "{} 条栈存在执行环境未标注的帧（§5.4 注意 6，Mixed Profile 下无法区分 Java 与 Native）",
                seen.stacks_missing_origin
            ),
        ));
    }
    if seen.truncated_stacks > 0 {
        out.push(Finding::of(
            Category::StackGap,
            Severity::Medium,
            Some(seen.truncated_stacks),
            seen.stacks,
            format!("{} 条栈被截断，其 Total 权重是下界", seen.truncated_stacks),
        ));
    }
    if input.stacks.is_empty() && total > 0 {
        out.push(Finding::of(
            Category::StackGap,
            Severity::Medium,
            Some(total),
            total,
            "未提供栈集合，栈完整性无法判定（本摘要不代表栈是完整的）".to_string(),
        ));
    }
    out
}

/// 类别 4：权重异常。
#[must_use]
pub fn check_weights(input: &Input<'_>, seen: &Observations) -> Vec<Finding> {
    let total = seen.samples;
    let mut out = Vec::new();
    if seen.non_finite_weights > 0 {
        out.push(
            Finding::of(
                Category::WeightAnomaly,
                Severity::Critical,
                Some(seen.non_finite_weights),
                total,
                format!(
                    "{} 条权重为 NaN 或无穷，任何含它的求和结果都不可解释",
                    seen.non_finite_weights
                ),
            )
            .with_issue(QualityIssue::InvalidUnit),
        );
    }
    if seen.negative_weights > 0 {
        out.push(
            Finding::of(
                Category::WeightAnomaly,
                Severity::High,
                Some(seen.negative_weights),
                total,
                format!("{} 条权重为负值", seen.negative_weights),
            )
            .with_issue(QualityIssue::InvalidUnit),
        );
    }
    if seen.invalid_weights > 0 {
        out.push(
            Finding::of(
                Category::WeightAnomaly,
                Severity::High,
                Some(seen.invalid_weights),
                total,
                format!(
                    "{} 条权重的单位或语义未声明（§18.3-1/2），不参与任何求和",
                    seen.invalid_weights
                ),
            )
            .with_issue(QualityIssue::InvalidUnit),
        );
    }
    if seen.type_incompatible_weights > 0 {
        out.push(Finding::of(
            Category::WeightAnomaly,
            Severity::High,
            Some(seen.type_incompatible_weights),
            total,
            format!(
                "{} 条权重语义与声明的 Profile 类型 {:?} 不相容（§18.3-5）",
                seen.type_incompatible_weights, input.profile_type
            ),
        ));
    }
    if seen.summable_groups > 1 {
        out.push(
            Finding::of(
                Category::WeightAnomaly,
                Severity::Medium,
                Some(total),
                total,
                format!(
                    "合格权重分成 {} 组不可相加的 (单位, 语义) 组合：{}（§9.5 要求分开统计）",
                    seen.summable_groups,
                    summable_groups(input).join(", ")
                ),
            )
            .with_issue(QualityIssue::InvalidUnit),
        );
    }
    out
}

/// 顺带记录的三项（§16.1 里符号解析、线程归属、环境元数据的观测值）。
#[must_use]
pub fn check_side_observations(input: &Input<'_>, seen: &Observations) -> Vec<Finding> {
    let mut out = Vec::new();
    if seen.unresolved_frames > 0 || seen.partially_resolved_frames > 0 {
        out.push(Finding::at(
            Category::SideRecord,
            ProfileQualityDimension::SymbolizationQuality,
            Severity::Medium,
            Some(seen.unresolved_frames + seen.partially_resolved_frames),
            input
                .stacks
                .iter()
                .map(|stack| stack.frames.len() as u64)
                .sum(),
            format!(
                "{} 帧符号解析失败、{} 帧仅部分解析（原始地址按 §18.4-4 保留）",
                seen.unresolved_frames, seen.partially_resolved_frames
            ),
        ));
    }
    if seen.unattributed_samples > 0 {
        out.push(Finding::at(
            Category::SideRecord,
            ProfileQualityDimension::ThreadAttribution,
            Severity::Medium,
            Some(seen.unattributed_samples),
            seen.samples,
            format!(
                "{} 条样本无法归属线程（§16.2.5 要求标记而不是用载体线程名替代）",
                seen.unattributed_samples
            ),
        ));
    }
    if let Some(recording) = input.recording {
        let missing = recording.missing_count() as u64;
        if missing > 0 {
            out.push(Finding::at(
                Category::SideRecord,
                ProfileQualityDimension::EnvironmentCompleteness,
                Severity::Low,
                Some(missing),
                9,
                format!("Recording 的 §5.3 九项里缺 {missing} 项元数据"),
            ));
        }
    } else {
        out.push(Finding::at(
            Category::SideRecord,
            ProfileQualityDimension::EnvironmentCompleteness,
            Severity::Info,
            None,
            9,
            "缺少 Recording，采集器/频率/时间范围等元数据无从记录".to_string(),
        ));
    }
    out
}

/// 组装 §16.1 摘要。
#[must_use]
pub fn summarize(input: &Input<'_>, seen: &Observations) -> QualitySummary {
    QualitySummary {
        // 不打分：`completeness` 只表达「本次检测看到了什么级别的事实」。
        // 无样本 → 无从判定；有样本但栈/Recording 缺失 → 只能算推断；齐备 → 观测。
        completeness: if seen.samples == 0 {
            QualityState::Unknown
        } else if seen.invalid_weights > 0
            || seen.non_finite_weights > 0
            || seen.dangling_stack_references > 0
            || seen.inconsistent_stack_counts > 0
        {
            QualityState::Conflicted
        } else if seen.samples_without_stack > 0
            || seen.unattributed_samples > 0
            || input.sampling_loss.is_none()
        {
            QualityState::Inferred
        } else {
            QualityState::Observed
        },
        sampling_loss: Some(
            input
                .sampling_loss
                .cloned()
                .unwrap_or_else(SamplingLoss::unknown),
        ),
        // 「丢样统计：受影响样本数」——只取采集器给的确数，不反推（见 check_sampling_loss）
        affected_samples: input.sampling_loss.and_then(|loss| loss.lost_count),
        unresolved_frames: (seen.stacks > 0).then_some(seen.unresolved_frames),
        truncated_stacks: (seen.stacks > 0).then_some(seen.truncated_stacks),
        unattributed_samples: (seen.samples > 0).then_some(seen.unattributed_samples),
        missing_environment_fields: input
            .recording
            .map(|recording| recording.missing_count() as u32),
        total_samples: Some(seen.samples),
        size: input.data_size,
    }
}

/// 该维度能否转到 §21.2 统一模型（给报告层用，避免 `maps_to` 散调用）。
#[must_use]
pub fn maps_to_unified(dimension: ProfileQualityDimension) -> Option<QualityDimension> {
    dimension.maps_to()
}

/// 该帧不是直接观测（推断调用或来源未记录）。
///
/// §18.4-6 要求「推断帧不得伪装直接采集」：判据本体在
/// [`jpa_domain::profile::FrameProvenance::is_dependable_as_observation`]，
/// 本层只把它包成一个可报告的事实，不新增判定。
#[must_use]
pub fn provenance_is_inferred(frame: &Frame) -> bool {
    !frame.inline_status.is_dependable_as_observation()
}
