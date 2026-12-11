//! 聚合上下文与加性 wrapper（WP-P4-004 的前置，JPA-02-003 §9.5、§13.4）。
//!
//! # 这个模块存在的唯一理由
//!
//! §9.5 列了六种「不能直接相加」的情况，§13.4 又加了「不同采样周期不比原始
//! count」。这些约束若只写在文档里，就总会在某处出现一句 `total += w.weight`——
//! 那是三行代码就能写出的 bug，而且写出来之后**测试结果仍然是个数字**，看不出问题。
//!
//! 因此本模块把求和做成**没有旁路**的类型：
//!
//! - 唯一的累加入口是 [`Sum::absorb`] / [`Sum::merged`]，二者都返回 [`Refusal`]
//!   而不是悄悄跳过；
//! - [`Sum`] 的字段全部私有，本 crate 的其它模块（`aggregate` / `metric` /
//!   `hotspot`）只能通过这两个方法改变数值——grep `self.weight +=` 在本 crate
//!   必须只有一处命中，那处就在 `Sum::add` 里；
//! - 可加性判据本身**不在本层重写**，而是委托
//!   [`jpa_domain::profile::AggregationContext::may_sum_with`]（`profile.rs:1709`）。
//!   本层只负责把拒绝原因拆得能写进报告。
//!
//! # 顺序无关与浮点末位
//!
//! 幺半性（`absorb` 只累加、`merge` 只合并）保证**分片 fold 与单线程顺序扫描得到
//! 同一个结果**。这里必须诚实：`f64` 加法不满足结合律，所以严格意义下的
//! 「任意分片顺序逐位相同」只在权重全为整数时成立。本类型因此跟踪
//! [`Sum::weight_is_exact`]——只要吸收过任何一个非整数权重就返回 `false`，
//! 报告侧据此声明「末位可能随分片顺序变化」，而不是假装浮点求和是幺半的。
//! 计数类权重（`WeightUnit::COUNT`，火焰图与 golden 对账的口径）恒为精确。

use jpa_domain::ids::RecordingId;
use jpa_domain::profile::{
    AggregationContext, ProfileType, Sample, SampleWeight, WeightSemantics, WeightUnit,
};

/// 本 crate 的排序口径：`(权重降序, 键升序)`。
///
/// 写成一个可复用常量而不散落在各 `sort_by` 里——跨轮可复现（P3 的
/// 「用例集合 diff = EQUIVALENT」验收口径）要求所有 Top-N 用同一个全序，
/// 任何一处漏了次键就会让并列权重的顺序随哈希迭代而变。
pub const ORDER_RULE: &str = "WEIGHT_DESC_KEY_ASC";

/// 一次聚合的口径声明：加性上下文 + 采样周期。
///
/// 周期不在 [`AggregationContext`] 里（domain 侧没有这个字段），但 §13.4 第 3 条
/// 「不同采样周期不得比较原始 count」必须由类型兜住，故在这一层补上。
/// `None` = 采集器未声明（collapsed 导出物就是这种），此时**不禁止**合并计数，
/// 但 [`Scope::period_is_declared`] 为假，报告侧必须披露。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    /// domain 侧的可加性上下文（单位、语义、Profile 类型、Recording）
    pub context: AggregationContext,
    /// 采样周期（纳秒），未声明为 `None`
    pub period_nanos: Option<u64>,
}

impl Scope {
    /// 以样本自身的权重声明一个上下文。
    ///
    /// `profile_type` 由调用方声明而不是从样本猜——`Sample` 里没有 Profile 类型字段
    /// （它在 `Recording`/`ProfileSession` 上），本层也不去反查，避免把「调用方没说」
    /// 变成「分析层替它说」。
    #[must_use]
    pub fn of(sample: &Sample, profile_type: ProfileType) -> Option<Self> {
        context_of(&sample.weight, profile_type).map(|context| Self {
            context,
            period_nanos: None,
        })
    }

    /// 补上声明的采样周期。
    #[must_use]
    pub fn with_period(mut self, period_nanos: u64) -> Self {
        self.period_nanos = Some(period_nanos);
        self
    }

    /// 周期是否声明过（决定「原始 count 可比」能不能说出口）。
    #[must_use]
    pub const fn period_is_declared(&self) -> bool {
        self.period_nanos.is_some()
    }

    /// 两个口径能否合入同一次求和；给出具体拒绝原因而非布尔。
    #[must_use]
    pub fn merge_refusal(&self, other: &Self) -> Option<Refusal> {
        if self.context.unit != other.context.unit {
            return Some(Refusal::UnitMismatch);
        }
        if self.context.semantics != other.context.semantics {
            return Some(Refusal::SemanticsMismatch);
        }
        if self.context.profile_type != other.context.profile_type {
            return Some(Refusal::ProfileTypeMismatch);
        }
        if self.context.recording_id != other.context.recording_id {
            return Some(Refusal::RecordingMismatch);
        }
        if self.context.is_cumulative_counter || other.context.is_cumulative_counter {
            return Some(Refusal::CumulativeCounter);
        }
        // 计数语义下的原始 count 依赖周期：周期不同就不比（§13.4 第 3 条）
        if self.context.semantics == WeightSemantics::SampleCount
            && matches!(
                (self.period_nanos, other.period_nanos),
                (Some(a), Some(b)) if a != b
            )
        {
            return Some(Refusal::PeriodMismatch);
        }
        // domain 侧的判据是最终裁决：本层的逐条拆分必须与它一致，不一致就是漂移
        if self.context.may_sum_with(&other.context) {
            None
        } else {
            Some(Refusal::DomainRefused)
        }
    }
}

/// 拒绝求和的原因（§9.5 六条 + 周期 + 两条构造性拒绝 + 两条数值拒绝）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Refusal {
    /// 权重单位或语义未声明，该样本不可参与任何求和（§18.3-5）
    WeightNotDeclared,
    /// 声明的 Profile 类型与权重语义不相容（如 wall 观测带 CPU 时间语义，§18.3-5）
    WeightInconsistent,
    /// 权重不是有限数值（NaN/±inf）。`SampleWeight::is_valid()` **不检查这一项**，
    /// 所以必须在本层拦下——否则一条 NaN 能把整棵树的数字全部毒成 NaN
    NotFinite,
    /// 权重为负。采样权重表达的是「该样本代表的量」，负值没有口径可言；
    /// 允许它进合计会让「权重降序」排序与 `Self + Σ子Self == Total` 同时失真
    Negative,
    /// 单位不同（§9.5-1）
    UnitMismatch,
    /// 权重语义不同（§9.5-2，同为纳秒的 CPU 与 wall 也在这里被拦）
    SemanticsMismatch,
    /// Profile 类型不同（§9.5-3、§13.4 第 5 条：CPU 与 wall-clock 分开）
    ProfileTypeMismatch,
    /// 跨 Recording 相加（§9.5-4，保守一律拒绝）
    RecordingMismatch,
    /// 累计计数器在缺少区间信息时不得累加（§9.5-5）
    CumulativeCounter,
    /// 采样周期不同，原始 count 不可比（§13.4 第 3 条）
    PeriodMismatch,
    /// 逐条判据都说得通但 domain 侧仍拒绝——两个口径出现了漂移，必须当缺陷查
    DomainRefused,
}

impl Refusal {
    /// 全部取值（供报告与测试穷举）。
    pub const ALL: [Refusal; 11] = [
        Refusal::WeightNotDeclared,
        Refusal::WeightInconsistent,
        Refusal::NotFinite,
        Refusal::Negative,
        Refusal::UnitMismatch,
        Refusal::SemanticsMismatch,
        Refusal::ProfileTypeMismatch,
        Refusal::RecordingMismatch,
        Refusal::CumulativeCounter,
        Refusal::PeriodMismatch,
        Refusal::DomainRefused,
    ];

    /// 写给报告的话：必须能被非作者读懂，且指回口径而不是指回代码。
    #[must_use]
    pub const fn explanation(self) -> &'static str {
        match self {
            Refusal::WeightNotDeclared => "权重单位或语义未声明，该样本不入合计",
            Refusal::WeightInconsistent => "权重语义与声明的 Profile 类型不相容",
            Refusal::NotFinite => "权重不是有限数值，该样本不入合计",
            Refusal::Negative => "权重为负值，缺乏可声明的统计口径，该样本不入合计",
            Refusal::UnitMismatch => "权重单位不同，不得相加",
            Refusal::SemanticsMismatch => "权重语义不同（如 CPU 时间与墙上时间），不得相加",
            Refusal::ProfileTypeMismatch => "Profile 类型不同（CPU 与 wall-clock 必须分开统计）",
            Refusal::RecordingMismatch => "跨 Recording 的样本不得直接相加",
            Refusal::CumulativeCounter => "累计计数器在缺少时间区间信息时不得累加",
            Refusal::PeriodMismatch => "采样周期不同，原始样本数不可比",
            Refusal::DomainRefused => "领域侧可加性判据拒绝（与本层逐条判定不一致，属实现漂移）",
        }
    }
}

/// 由样本权重与声明的类型构造可加性上下文；语义不合格即 `None`（不猜）。
#[must_use]
pub fn context_of(weight: &SampleWeight, profile_type: ProfileType) -> Option<AggregationContext> {
    if !weight.is_valid() {
        return None;
    }
    if !weight.is_consistent_with(profile_type) {
        return None;
    }
    Some(AggregationContext {
        recording_id: RecordingId::nil(),
        profile_type,
        unit: weight.unit,
        semantics: weight.semantics,
        is_cumulative_counter: false,
    })
}

/// 一个聚合格子：口径 + 累计值 + 被拒计数。
///
/// 字段私有是**功能的一部分**：公开 `weight` 就等于给 §9.5 开了一条旁路。
#[derive(Debug, Clone, PartialEq)]
pub struct Sum {
    scope: Scope,
    weight: f64,
    count: u64,
    /// 吸收过的权重是否全为整数（决定 `weight` 是否逐位可复现）
    integral: bool,
    /// 被拒绝的样本数（不是「没数据」，是「有数据但不能加」）
    rejected: u64,
}

impl Sum {
    /// 以给定口径构造零元（幺半的单位元：`merged(zero, x) == x`）。
    #[must_use]
    pub const fn zero(scope: Scope) -> Self {
        Self {
            scope,
            weight: 0.0,
            count: 0,
            integral: true,
            rejected: 0,
        }
    }

    /// 以一条样本的口径开一个格子，并吸收该样本。
    ///
    /// 样本自身语义不合格时返回 [`Refusal`]，调用方决定是丢弃还是单独统计——
    /// 本层不替调用方丢数据。
    pub fn starting(sample: &Sample, profile_type: ProfileType) -> Result<Self, Refusal> {
        let scope = Scope::of(sample, profile_type).ok_or_else(|| {
            if sample.weight.is_valid() {
                Refusal::WeightInconsistent
            } else {
                Refusal::WeightNotDeclared
            }
        })?;
        let mut out = Self::zero(scope);
        out.absorb(sample)?;
        Ok(out)
    }

    /// 吸收一条样本。被拒时样本数计入 [`Sum::rejected`]，返回值说明原因。
    ///
    /// 口径不一致**不是**被拒的理由，而是用法错误：`recording_id` 与单位来自格子自身，
    /// 样本换了 Recording 只会体现在「另一个格子」里，因为格子是按口径建的。
    pub fn absorb(&mut self, sample: &Sample) -> Result<(), Refusal> {
        if !sample.weight.is_valid() {
            self.rejected += 1;
            return Err(Refusal::WeightNotDeclared);
        }
        if !sample
            .weight
            .is_consistent_with(self.scope.context.profile_type)
        {
            self.rejected += 1;
            return Err(Refusal::WeightInconsistent);
        }
        if sample.weight.unit != self.scope.context.unit
            || sample.weight.semantics != self.scope.context.semantics
        {
            self.rejected += 1;
            return Err(Refusal::SemanticsMismatch);
        }
        // 数值有效性先于符号判定：`NaN < 0.0` 为假，若先判负号 NaN 会漏网
        if !sample.weight.value.is_finite() {
            self.rejected += 1;
            return Err(Refusal::NotFinite);
        }
        if sample.weight.value < 0.0 {
            self.rejected += 1;
            return Err(Refusal::Negative);
        }
        let integral = sample.weight.value.fract() == 0.0;
        self.absorb_addend(sample.weight.value, integral);
        Ok(())
    }

    /// 吸收一个已知的权重数值（给「按路径合并后的中间量」用，避免二次换算）。
    pub fn absorb_addend(&mut self, value: f64, integral: bool) {
        self.add(value, integral, 1);
    }

    /// 吸收一个**已汇总**的量：值与条数一起搬过来（分片合并时的树/格子嫁接）。
    ///
    /// 不走这条路就得写成 `for _ in 0..count { add(0.0) }`，那是把 O(样本数)
    /// 藏进一个看似无害的循环里。校验仍在本函数内，累加仍在 [`Sum::add`]。
    pub fn absorb_aggregate(
        &mut self,
        value: f64,
        integral: bool,
        occurrences: u64,
    ) -> Result<(), Refusal> {
        if !value.is_finite() {
            self.rejected += 1;
            return Err(Refusal::NotFinite);
        }
        if value < 0.0 {
            self.rejected += 1;
            return Err(Refusal::Negative);
        }
        self.add(value, integral, occurrences);
        Ok(())
    }

    /// 全 crate 唯一的一处权重累加。
    ///
    /// `absorb`（一条样本）、`absorb_addend`（一个中间量）、`absorb_aggregate`
    /// （一个已汇总的格子）、`merged`（一个格子）四个入口最终都走这里，
    /// 于是要证明幺半性只需证明这一个函数。
    fn add(&mut self, value: f64, integral: bool, occurrences: u64) {
        self.weight += value;
        self.count = self.count.saturating_add(occurrences);
        self.integral &= integral;
    }

    /// 合并两个格子（幺半 merge）。口径不合即拒绝，两侧数据都不丢。
    pub fn merged(mut self, other: Self) -> Result<Self, Refusal> {
        if let Some(reason) = self.scope.merge_refusal(&other.scope) {
            self.rejected = self
                .rejected
                .saturating_add(other.rejected)
                .saturating_add(other.count);
            return Err(reason);
        }
        // 相加后溢出成 inf 同样不可入合计：报告里出现 inf 与出现 NaN 一样是废数
        if !(self.weight + other.weight).is_finite() {
            self.rejected = self
                .rejected
                .saturating_add(other.rejected)
                .saturating_add(other.count);
            return Err(Refusal::NotFinite);
        }
        self.add(other.weight, other.integral, other.count);
        self.rejected = self.rejected.saturating_add(other.rejected);
        Ok(self)
    }

    /// 累计权重。
    #[must_use]
    pub const fn weight(&self) -> f64 {
        self.weight
    }

    /// 吸收进来的样本条数。
    #[must_use]
    pub const fn count(&self) -> u64 {
        self.count
    }

    /// 被拒绝的条数（「有这些样本但不能加」的账面）。
    #[must_use]
    pub const fn rejected(&self) -> u64 {
        self.rejected
    }

    /// 本格子的权重是否逐位可复现（见模块头「顺序无关与浮点末位」）。
    #[must_use]
    pub const fn weight_is_exact(&self) -> bool {
        self.integral
    }

    /// 口径。
    #[must_use]
    pub const fn scope(&self) -> &Scope {
        &self.scope
    }

    /// 与其它格子能否相加（委托 domain，本层不复写判据）。
    #[must_use]
    pub fn may_sum_with(&self, other: &Self) -> bool {
        self.scope.context.may_sum_with(&other.scope.context)
    }

    /// 本格子的单位标签（报告里必须带单位，JPA-09-003 §8.2）。
    #[must_use]
    pub const fn unit(&self) -> WeightUnit {
        self.scope.context.unit
    }

    /// 本格子的权重语义。
    #[must_use]
    pub const fn semantics(&self) -> WeightSemantics {
        self.scope.context.semantics
    }
}

/// 声明为累计计数器的口径（§9.5-5 的显式形态）。
///
/// 只有这一条路径能造出 `is_cumulative_counter = true` 的格子，于是「谁把样本
/// 当成了计数器」在代码里可 grep，而不是散落在各处赋值。
#[must_use]
pub fn cumulative_scope(weight: &SampleWeight, profile_type: ProfileType) -> Option<Scope> {
    context_of(weight, profile_type).map(|mut context| {
        context.is_cumulative_counter = true;
        Scope {
            context,
            period_nanos: None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::ids::SampleId;
    use jpa_domain::profile::{Sample, SampleType, SampleWeight, WeightSemantics, WeightUnit};
    use jpa_kernel::{QualityState, Timestamp};

    fn sample(weight: SampleWeight) -> Sample {
        let mut built = Sample::new(
            SampleId::new(),
            RecordingId::new(),
            // 时刻只用于满足 `Sample::new` 的必填项，本层不参与计算
            Timestamp::from_raw(
                1_700_000_000_000,
                jpa_kernel::RawUnit::Millisecond,
                jpa_kernel::ClockDomainId::host_wall_clock(),
                jpa_kernel::TimeScale::UnixTime,
            ),
            weight,
            "jdk.ExecutionSample",
        )
        .expect("样本必填四项齐备");
        built.sample_type = SampleType::CpuSample;
        built.sample_quality = QualityState::Observed;
        built.source_sample_id = Some("src-1".to_string());
        built
    }

    fn counted(value: f64) -> SampleWeight {
        SampleWeight::raw(value, WeightUnit::Count, WeightSemantics::SampleCount)
    }

    #[test]
    fn undeclared_weight_is_refused_not_defaulted() {
        let loose = SampleWeight::raw(3.0, WeightUnit::Unknown, WeightSemantics::Unknown);
        let mut cell = Sum::starting(&sample(counted(1.0)), ProfileType::CpuSampling)
            .expect("计数语义的样本可开格子");
        assert_eq!(
            cell.absorb(&sample(loose)),
            Err(Refusal::WeightNotDeclared),
            "单位未声明必须被拒，而不是按 1 计入"
        );
        assert_eq!(cell.rejected(), 1, "被拒的条数要留账面");
        assert_eq!(cell.weight(), 1.0, "被拒的样本不得进合计");
    }

    #[test]
    fn cpu_and_wall_weights_never_sum_even_in_the_same_unit() {
        let cpu = SampleWeight::raw(
            10.0,
            WeightUnit::Nanosecond,
            WeightSemantics::CpuTimeEstimate,
        );
        let wall = SampleWeight::raw(
            10.0,
            WeightUnit::Nanosecond,
            WeightSemantics::WallTimeEstimate,
        );
        let left = Sum::starting(&sample(cpu), ProfileType::CpuSampling).expect("CPU 口径成立");
        let right =
            Sum::starting(&sample(wall), ProfileType::WallClockSampling).expect("wall 口径成立");
        let reason = left
            .merged(right)
            .expect_err("同为纳秒的 CPU 与 wall 不得相加（§13.4 第 5 条）");
        assert_eq!(reason, Refusal::SemanticsMismatch, "实际 {reason:?}");
    }

    #[test]
    fn wall_observation_carrying_cpu_semantics_is_refused_at_construction() {
        let mislabeled = SampleWeight::raw(
            10.0,
            WeightUnit::Nanosecond,
            WeightSemantics::CpuTimeEstimate,
        );
        let cell = Sum::starting(&sample(mislabeled), ProfileType::WallClockSampling);
        assert_eq!(cell.err(), Some(Refusal::WeightInconsistent), "§18.3-5");
    }

    #[test]
    fn cross_recording_merge_is_refused() {
        let mut left = Sum::starting(&sample(counted(2.0)), ProfileType::CpuSampling).unwrap();
        let mut right = Sum::starting(&sample(counted(3.0)), ProfileType::CpuSampling).unwrap();
        left.scope.context.recording_id = RecordingId::new();
        right.scope.context.recording_id = RecordingId::new();
        assert_eq!(
            left.merged(right).err(),
            Some(Refusal::RecordingMismatch),
            "§9.5-4 跨 Recording 一律拒绝"
        );
    }

    #[test]
    fn differing_sampling_periods_block_raw_count_comparison() {
        let left = Sum::zero(
            Scope::of(&sample(counted(1.0)), ProfileType::CpuSampling)
                .unwrap()
                .with_period(10_000_000),
        );
        let right = Sum::zero(
            Scope::of(&sample(counted(1.0)), ProfileType::CpuSampling)
                .unwrap()
                .with_period(20_000_000),
        );
        assert_eq!(
            left.merged(right).err(),
            Some(Refusal::PeriodMismatch),
            "§13.4 第 3 条：周期不同不比原始 count"
        );
    }

    #[test]
    fn merge_is_a_commutative_monoid_over_integral_counts() {
        // 幺半证明：左零元、右零元、结合律三条都要过，否则分片 fold 的结果不可信
        let base =
            || Sum::starting(&sample(counted(1.0)), ProfileType::CpuSampling).expect("口径成立");
        let zero = base().scope.clone();
        let a = Sum::zero(zero.clone()).merged(base()).expect("零元合并");
        assert_eq!(a.weight(), 1.0);
        assert_eq!(a.count(), 1);
        let b = base().merged(Sum::zero(zero)).expect("右零元");
        assert_eq!((b.weight(), b.count()), (1.0, 1));
        // 结合律：分片策略不同（先合前两条 vs 先后两条）必须给出同一个数
        let cell = |value: f64| {
            Sum::starting(&sample(counted(value)), ProfileType::CpuSampling).expect("口径成立")
        };
        let left = cell(2.0)
            .merged(cell(3.0))
            .expect("a+b")
            .merged(cell(4.0))
            .expect("(a+b)+c");
        let right = cell(2.0)
            .merged(cell(3.0).merged(cell(4.0)).expect("b+c"))
            .expect("a+(b+c)");
        assert_eq!(left.weight(), right.weight());
        assert_eq!(left.count(), right.count());
        assert_eq!(left.weight(), 9.0, "幺半合并的总量就是三条样本之和");
        assert!(left.weight_is_exact(), "计数权重的和逐位可复现");
    }

    #[test]
    fn fractional_weights_are_marked_as_float_order_sensitive() {
        let mut cell = Sum::starting(
            &sample(SampleWeight::raw(
                0.1,
                WeightUnit::Millisecond,
                WeightSemantics::CpuTimeEstimate,
            )),
            ProfileType::CpuSampling,
        )
        .expect("毫秒 CPU 口径成立");
        assert!(!cell.weight_is_exact(), "0.1 不可精确表示，必须打标");
        cell.absorb_addend(2.0, true);
        assert!(!cell.weight_is_exact(), "一旦吸收过非整数就永久为假");
    }

    #[test]
    fn non_finite_and_negative_weights_are_refused_before_summing() {
        // `SampleWeight::is_valid()` 不查有限性与正负（已核实 profile.rs:585-597），
        // 所以这一层是唯一的拦阻点；漏过去的话，一条 NaN 会把整棵树的数字毒掉。
        let mut cell = Sum::starting(&sample(counted(5.0)), ProfileType::CpuSampling).unwrap();
        assert_eq!(
            cell.absorb(&sample(counted(f64::NAN))),
            Err(Refusal::NotFinite),
            "NaN 不得因为『语义合法』就进合计"
        );
        assert_eq!(
            cell.absorb(&sample(counted(f64::INFINITY))),
            Err(Refusal::NotFinite)
        );
        assert_eq!(cell.absorb(&sample(counted(-3.0))), Err(Refusal::Negative));
        assert_eq!(cell.weight(), 5.0, "三条脏样本都不改合计");
        assert_eq!(cell.rejected(), 3);
        assert_eq!(cell.count(), 1, "计数只记真正入合计的样本");
    }

    #[test]
    fn cumulative_counter_cannot_be_merged_at_all() {
        let scope = cumulative_scope(
            &SampleWeight::raw(1.0, WeightUnit::Count, WeightSemantics::SampleCount),
            ProfileType::CpuSampling,
        )
        .expect("计数器口径");
        let left = Sum::zero(scope.clone());
        let right = Sum::zero(scope);
        assert_eq!(
            left.merged(right).err(),
            Some(Refusal::CumulativeCounter),
            "§9.5-5：累计计数器缺区间信息一律不累加"
        );
    }

    #[test]
    fn every_refusal_explains_itself() {
        for reason in Refusal::ALL {
            assert!(
                reason.explanation().chars().count() > 8,
                "{reason:?} 的话术太短，报告里读不出该怎么办"
            );
        }
        assert_eq!(Refusal::ALL.len(), 11, "拒绝原因集合变化要同步报告模板");
    }
}
