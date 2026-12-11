//! 热点 Top-N（WP-P4-006，JPA-02-003 §8.4、§9.4、§13.3）。
//!
//! # 四条轴，各自回答不同问题
//!
//! | 轴 | 键 | 默认排序口径 | 为什么是这个口径 |
//! |---|---|---|---|
//! | 线程 | [`ThreadKey`](crate::aggregate::ThreadKey) | Total 权重 | 「哪个线程忙」= 落在该线程上的全部样本量 |
//! | 方法 | [`FrameKey`](crate::aggregate::FrameKey) | **Self** 权重 | 「哪个方法自身耗时」——Total 会把整条调用链的账算到根帧头上 |
//! | 类 | 帧身份/符号名派生 | **Self** 权重 | 见下节：类的 Total 天然双计，只有 Self 可加 |
//! | 调用栈 | 树的 root→node 路径 | Total 权重 | 火焰图上「最热的那条链」就是节点 Total |
//!
//! # 固定堆选择，不做全排序
//!
//! [`Shard::rows`](crate::aggregate::Shard::rows) 会排序全部键（那是给完整表格导出用的）。
//! Top-N 走另一条路：按键的稳定迭代顺序逐条投入一个容量上界为 `n` 的
//! [`BinaryHeap<std::cmp::Reverse<HeapItem>>`]，超出即淘汰堆顶。堆顶**恰好**是
//! [`ORDER_RULE`](crate::context::ORDER_RULE) 意义上的末位（权重最小、并列时键最大），
//! 所以被淘汰的就是最该出局的那条。代价是 O(候选数 · log n) 而不是 O(候选数 · log 候选数)
//! ——十万级方法数下这是量级差别，`tests/resource_budget.rs` 断言的
//! 「峰值随键基数而非样本数增长」也依赖候选不被二次复制。
//!
//! 正确性由 `heap_matches_a_full_sort` 钉住：同一输入下堆选与全排序逐条相同。
//! 少了这条断言，「更快」就只是自称。
//!
//! # 类轴的 Total 会双计，必须写进产物而不是藏起来
//!
//! 一条栈 `com.Foo#a;com.Foo#b;c` 使 `com.Foo` 的 Total 计两次（两个帧都属于它）。
//! 于是「类 Total 之和」**超过**全 Profile 权重合计，单类占比可以大于 100%。
//! 这不是 bug，是 inclusive 语义在多帧同类下的必然结果，所以：
//!
//! - 排序一律用 **Self**（每条栈恰好贡献一个叶子 Self，`Σ Self == 合计` 恒成立）；
//! - [`Entry::is_total_inflated`] 给出该键折叠了几个方法键；
//! - [`Axis::disclosure`] 把「类名是派生证据、Total 会双计」这句话带到每张表里。
//!
//! # 分母是入参，不是推导
//!
//! §8.4 要求「占比分母显式声明」。每个 [`Entry`] 都带 [`Ratio`]，其中含 `basis`
//! 标签与实际分母值；计数口径强制以样本条数作分母（否则「30% 的样本」与
//! 「30% 的时间」会在同一张表里混淆）。caveat 文案逐字转引
//! [`ProfileMetric::caveat`]，本层不重写。
//!
//! # Partial Result
//!
//! [`Aggregation::refusals`] 或 [`FrameTree::refusals`] 非空 ⇒ [`TopN::partial`]
//! 为真并带出拒绝账面。被拒样本既不在分子也不在分母里，所以整表是「基于已接受
//! 样本的排名」，报告必须把这句话说出来（[`TopN::lines`] 会自动追加那一行）。

use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap};

use jpa_domain::profile::{ProfileMetric, ProfileType, WeightSemantics, WeightUnit};

use crate::aggregate::{Aggregation, IdentityKind};
use crate::context::Refusal;
use crate::metric::{Denominator, FrameTree, NodeId, Ratio};

/// 热点轴。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Axis {
    /// 热点线程
    Thread,
    /// 热点方法
    Method,
    /// 热点类（类名由帧身份/符号名派生，不是独立采集证据）
    Class,
    /// 热点调用栈（聚合树上的 root→node 路径）
    Stack,
}

impl Axis {
    /// 全部取值（供报告穷举与基数断言，对应 §13.3 的四类热点）。
    pub const ALL: [Axis; 4] = [Axis::Thread, Axis::Method, Axis::Class, Axis::Stack];

    /// 该轴的默认排序口径。
    #[must_use]
    pub const fn default_rank(self) -> Rank {
        match self {
            Axis::Thread => Rank::TotalWeight,
            Axis::Method | Axis::Class => Rank::SelfWeight,
            Axis::Stack => Rank::TotalWeight,
        }
    }

    /// 轴名（报告表头）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Axis::Thread => "热点线程",
            Axis::Method => "热点方法",
            Axis::Class => "热点类",
            Axis::Stack => "热点调用栈",
        }
    }

    /// 该轴必须随数字同现的口径声明。
    #[must_use]
    pub const fn disclosure(self) -> &'static str {
        match self {
            Axis::Thread => {
                "线程名只做展示，键取线程身份；身份缺失或未归属的样本单独成桶，不并入任何具名线程"
            }
            Axis::Method => {
                "按符号名合并的方法键不代表唯一方法（重载与多 ClassLoader 场景可能并栏）"
            }
            Axis::Class => {
                "类名由帧名派生而非采集证据；同一栈内同类多帧会使类 Total 双计，故排名一律用 Self"
            }
            Axis::Stack => "调用栈条目是聚合树上的 root→node 路径，同一路径的多条原始栈已合并计权",
        }
    }

    /// 取该轴的结果表。
    #[must_use]
    pub fn of(self, hotspots: &Hotspots) -> &TopN {
        match self {
            Axis::Thread => &hotspots.threads,
            Axis::Method => &hotspots.methods,
            Axis::Class => &hotspots.classes,
            Axis::Stack => &hotspots.stacks,
        }
    }
}

/// 排名口径（§9.4 四对 Self/Total 指标里可排序的那四个）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rank {
    /// Self 权重
    SelfWeight,
    /// Total 权重
    TotalWeight,
    /// Self 样本条数
    SelfCount,
    /// Total 样本条数
    TotalCount,
}

impl Rank {
    /// 全部取值。
    pub const ALL: [Rank; 4] = [
        Rank::SelfWeight,
        Rank::TotalWeight,
        Rank::SelfCount,
        Rank::TotalCount,
    ];

    /// 是否为计数口径（决定分母与指标走哪一套）。
    #[must_use]
    pub const fn is_count(self) -> bool {
        matches!(self, Rank::SelfCount | Rank::TotalCount)
    }

    /// 该口径的名义指标（权重口径会被 [`rank_metric`] 换成语义正确的 §9.4 指标）。
    #[must_use]
    pub const fn metric(self) -> ProfileMetric {
        match self {
            Rank::SelfWeight => ProfileMetric::SelfWeight,
            Rank::TotalWeight => ProfileMetric::TotalWeight,
            Rank::SelfCount => ProfileMetric::SelfSampleCount,
            Rank::TotalCount => ProfileMetric::TotalSampleCount,
        }
    }

    /// 口径名（写进产物的机器可读标签）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Rank::SelfWeight => "SELF_WEIGHT",
            Rank::TotalWeight => "TOTAL_WEIGHT",
            Rank::SelfCount => "SELF_SAMPLE_COUNT",
            Rank::TotalCount => "TOTAL_SAMPLE_COUNT",
        }
    }

    /// 另一套口径（权重 ↔ 计数），用于每条记录并列展示两套数字。
    #[must_use]
    pub const fn opposite(self) -> Rank {
        match self {
            Rank::SelfWeight => Rank::SelfCount,
            Rank::TotalWeight => Rank::TotalCount,
            Rank::SelfCount => Rank::SelfWeight,
            Rank::TotalCount => Rank::TotalWeight,
        }
    }
}

/// 把口径换成语义正确的 §9.4 指标（纳秒 + CPU 语义 ⇒ `SelfCpuTime`）。
///
/// 计数口径与单位无关，直接返回名义指标。
#[must_use]
pub fn rank_metric(rank: Rank, unit: WeightUnit, semantics: WeightSemantics) -> ProfileMetric {
    if rank.is_count() {
        return rank.metric();
    }
    let (self_metric, total_metric) = crate::metric::weight_metrics_for(unit, semantics);
    if rank == Rank::SelfWeight || rank == Rank::SelfCount {
        self_metric
    } else {
        total_metric
    }
}

/// 权重值的可比较包装。
///
/// `f64` 只有偏序：直接 `partial_cmp().unwrap_or(Equal)` 会把 NaN 判成「与任何值
/// 相等」，破坏堆的传递律（同一堆里出现两个「最大」，淘汰谁取决于插入顺序——
/// 那是可复现性的隐形漏洞）。[`f64::total_cmp`] 是全序；上游
/// [`Sum::absorb`](crate::context::Sum::absorb) 又已拦掉非有限权重，两层各管一半。
#[derive(Debug, Clone, Copy)]
pub struct Weight(f64);

// `Eq` 手写成按位相等：与 `total_cmp` 同序（NaN 不等于自身、`-0.0` 与 `0.0` 区分），
// 因此 `Ord` 与 `Eq` 不会给出矛盾的全序。
impl PartialEq for Weight {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for Weight {}

impl Weight {
    /// 包装一个权重值。
    #[must_use]
    pub const fn new(value: f64) -> Self {
        Self(value)
    }

    /// 原值。
    #[must_use]
    pub const fn get(self) -> f64 {
        self.0
    }
}

impl Ord for Weight {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl PartialOrd for Weight {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// 一条热点记录。
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// 展示标签（线程键标签 / 帧展示名 / 类名 / 栈路径）
    pub label: String,
    /// 排名口径
    pub rank: Rank,
    /// 该口径下的值
    pub value: Weight,
    /// Self 权重
    pub self_weight: f64,
    /// Total 权重
    pub total_weight: f64,
    /// Self 样本条数
    pub self_count: u64,
    /// Total 样本条数
    pub total_count: u64,
    /// 排名口径的占比（分母与口径标签都在里面）
    pub share: Ratio,
    /// Total 权重占比——火焰图宽度口径，也是类轴双计的直接信号
    pub inclusive_share: Ratio,
    /// 另一套口径（权重↔计数）的占比，供报告并列展示
    pub cross_share: Ratio,
    /// 身份档位（线程/类轴为 `None`）
    pub identity: Option<IdentityKind>,
    /// 线程轴：该键是否足以声称「就是这个线程」
    pub is_attributable: Option<bool>,
    /// 折叠进该标签的方法键个数（类轴专用；1 表示无双计）
    pub folded_keys: u64,
    /// 调用栈轴：路径深度（其余轴为 `None`）
    pub depth: Option<u32>,
    /// 该格子的权重是否逐位可复现
    pub weight_is_exact: bool,
}

impl Entry {
    /// 该标签是否折叠了多个方法键（类轴上即「Total 双计」的信号）。
    #[must_use]
    pub const fn is_total_inflated(&self) -> bool {
        self.folded_keys > 1
    }

    /// 占比文本。
    #[must_use]
    pub fn share_text(&self) -> String {
        self.share.text()
    }

    /// 随数字同现的口径提醒（§9.4 原文转引）。
    #[must_use]
    pub fn caveat(&self) -> &'static str {
        self.share.caveat()
    }

    /// 一行报告文本：`标签 值 (占比, 分母 basis) — caveat`。
    #[must_use]
    pub fn line(&self) -> String {
        format!(
            "{} {} ({} / 分母 {}) — {}",
            self.label,
            format_value(self.value.get()),
            self.share_text(),
            self.share.basis,
            self.caveat()
        )
    }
}

/// 数值展示：整数值不带小数点，避免 `10.0` 这种噪声。
fn format_value(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.3}")
    }
}

/// 一次 Top-N 选择的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct TopN {
    /// 轴
    pub axis: Axis,
    /// 排名口径
    pub rank: Rank,
    /// 请求的上限
    pub limit: usize,
    /// 已按 [`ORDER_RULE`](crate::context::ORDER_RULE) 排好
    pub entries: Vec<Entry>,
    /// 候选总数（淘汰了多少一目了然，比只给 `entries.len()` 诚实）
    pub candidates: usize,
    /// 是否发生截断
    pub truncated: bool,
    /// 分母标签
    pub basis: String,
    /// 实际分母值
    pub denominator: f64,
    /// 是否存在被拒样本（⇒ 结果不完整）
    pub partial: bool,
    /// 拒绝账面（`partial` 为真时非空），按原因升序
    pub refusals: Vec<(Refusal, u64)>,
    /// 排名口径的 §9.4 指标
    pub metric: ProfileMetric,
    /// 该轴的口径声明
    pub disclosure: &'static str,
}

impl TopN {
    /// 并入另一份拒绝账面（栈轴要把 `FrameTree` 侧的账叠加进来）。
    pub fn absorb_refusals(&mut self, extra: &[(Refusal, u64)]) {
        for (reason, count) in extra {
            match self.refusals.iter_mut().find(|(known, _)| known == reason) {
                Some(slot) => slot.1 = slot.1.saturating_add(*count),
                None => self.refusals.push((*reason, *count)),
            }
        }
        self.refusals.sort_by_key(|(reason, _)| *reason);
        self.partial = self.refused_total() > 0;
    }

    /// 前 `k` 条（`k` 大于长度时给全部）。
    #[must_use]
    pub fn top(&self, k: usize) -> &[Entry] {
        &self.entries[..self.entries.len().min(k)]
    }

    /// 被淘汰的条数。
    #[must_use]
    pub fn dropped(&self) -> usize {
        self.candidates.saturating_sub(self.entries.len())
    }

    /// 被拒样本总数。
    #[must_use]
    pub fn refused_total(&self) -> u64 {
        self.refusals.iter().map(|(_, count)| *count).sum()
    }

    /// 是否存在占比 >100% 的行（类轴双计、或分母选小的直接信号）。
    ///
    /// 同时看排名占比与 Total 权重占比：类轴默认按 Self 排名，双计只会在
    /// Total 侧跨过 100%，只看前者就等于「信号存在但没人读」。
    #[must_use]
    pub fn has_out_of_range_share(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.share.is_out_of_range() || entry.inclusive_share.is_out_of_range())
    }

    /// 报告正文行（Stage 6 的 CLI / Markdown 直接复用，不各写一份格式化）。
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let mut out = vec![format!(
            "{}（口径 {}，指标 {:?}，分母 {}={}，候选 {}，截断 {}）",
            self.axis.label(),
            self.rank.label(),
            self.metric,
            self.basis,
            format_value(self.denominator),
            self.candidates,
            self.truncated
        )];
        out.extend(self.entries.iter().enumerate().map(|(index, entry)| {
            let mut line = format!("{}. {}", index + 1, entry.line());
            if entry.is_attributable == Some(false) {
                line.push_str(" [线程身份缺失，不代表单个线程]");
            }
            if let Some(kind) = entry.identity {
                if !kind.may_claim_same_method() {
                    line.push_str(&format!(" [身份档位 {}]", kind.explanation()));
                }
            }
            if entry.is_total_inflated() {
                line.push_str(&format!(
                    " [折叠 {} 个方法键，Total 占比 {}]",
                    entry.folded_keys,
                    entry.inclusive_share.text()
                ));
            }
            if !entry.weight_is_exact {
                line.push_str(" [浮点末位随分片顺序]");
            }
            line
        }));
        if self.partial {
            out.push(format!(
                "结果为 Partial：{} 条样本被拒绝参与求和（{}），本表只反映已接受样本",
                self.refused_total(),
                self.refusals
                    .iter()
                    .map(|(reason, count)| format!("{reason:?}×{count}"))
                    .collect::<Vec<_>>()
                    .join("、")
            ));
        }
        out.push(format!("口径：{}", self.disclosure));
        out
    }
}

/// 四条轴的热点全景。
#[derive(Debug, Clone, PartialEq)]
pub struct Hotspots {
    /// 热点线程
    pub threads: TopN,
    /// 热点方法
    pub methods: TopN,
    /// 热点类
    pub classes: TopN,
    /// 热点调用栈
    pub stacks: TopN,
    /// 权重是否逐位可复现（浮点末位披露）
    pub weight_is_exact: bool,
    /// 声明的 Profile 类型（决定报告能否说「CPU 时间」）
    pub profile_type: ProfileType,
    /// 观测条数（含被拒）
    pub observed: u64,
    /// 入合计条数
    pub absorbed: u64,
    /// 键预算耗尽时的完整性声明原文（[`Aggregation::completeness_note`] 透传），
    /// `None` = 未降级。
    ///
    /// 与 [`Hotspots::is_truncated`] 是两回事：后者是「Top-N 只取前 N」，数字本身
    /// 仍是全量；前者是「有些键根本没拿到格子」，逐键明细已经不全。把两者混为
    /// 一谈会让报告用「已截断」掩盖掉真正的数据缺失。
    pub completeness: Option<String>,
}

impl Hotspots {
    /// 按轴取表。
    #[must_use]
    pub fn of(&self, axis: Axis) -> &TopN {
        axis.of(self)
    }

    /// 任一轴被截断 ⇒ 整体是截断视图，报告不许拿它当全量。
    #[must_use]
    pub fn is_truncated(&self) -> bool {
        Axis::ALL.iter().any(|axis| self.of(*axis).truncated)
    }

    /// 任一轴带被拒样本 ⇒ 整体为 Partial。
    #[must_use]
    pub fn is_partial(&self) -> bool {
        Axis::ALL.iter().any(|axis| self.of(*axis).partial)
    }

    /// 是否因键预算而降级（逐帧明细不完整）。
    #[must_use]
    pub fn is_degraded(&self) -> bool {
        self.completeness.is_some()
    }
}

/// 以各轴默认口径出四条 Top-N。
///
/// 调用栈轴的**分母**取自 `aggregation`（合计权重是权威口径，树侧只做形状），
/// 因此两者必须来自同一批样本——`metric.rs` 的
/// [`FrameTree::rollup_total`](crate::metric::FrameTree::rollup_total) 逐键对账
/// 正是这条前提的验证点。
#[must_use]
pub fn hotspots(
    aggregation: &Aggregation,
    tree: &FrameTree,
    limit: usize,
    denominator: &Denominator,
) -> Hotspots {
    let mut stacks = hot_paths(aggregation, tree, limit, denominator);
    // 树侧的拒绝账面与聚合侧同表披露，否则「树里丢了 N 条」在栈轴上不可见
    stacks.absorb_refusals(&tree.refusals().entries());
    Hotspots {
        weight_is_exact: aggregation.weight_is_exact(),
        profile_type: aggregation.profile_type(),
        observed: aggregation.observed(),
        absorbed: aggregation.absorbed(),
        completeness: aggregation.completeness_note(),
        threads: hot_threads(aggregation, limit, denominator),
        methods: hot_methods(aggregation, limit, denominator),
        classes: hot_classes(aggregation, limit, denominator),
        stacks,
    }
}

/// 指定轴 + 指定口径的通用入口（CLI 的 `--sort`/`--axis` 走这里）。
#[must_use]
pub fn hotspots_on(
    aggregation: &Aggregation,
    tree: &FrameTree,
    axis: Axis,
    rank: Rank,
    limit: usize,
    denominator: &Denominator,
) -> TopN {
    match axis {
        Axis::Thread | Axis::Method => {
            from_aggregation(aggregation, axis, rank, limit, denominator)
        }
        Axis::Class => hot_classes_on(aggregation, rank, limit, denominator),
        Axis::Stack => hot_paths_on(aggregation, tree, rank, limit, denominator),
    }
}

/// 热点线程（默认 Total 权重）。
#[must_use]
pub fn hot_threads(aggregation: &Aggregation, limit: usize, denominator: &Denominator) -> TopN {
    from_aggregation(
        aggregation,
        Axis::Thread,
        Axis::Thread.default_rank(),
        limit,
        denominator,
    )
}

/// 热点方法（默认 Self 权重）。
#[must_use]
pub fn hot_methods(aggregation: &Aggregation, limit: usize, denominator: &Denominator) -> TopN {
    from_aggregation(
        aggregation,
        Axis::Method,
        Axis::Method.default_rank(),
        limit,
        denominator,
    )
}

/// 热点类（默认 Self 权重，理由见模块头「类轴的 Total 会双计」）。
#[must_use]
pub fn hot_classes(aggregation: &Aggregation, limit: usize, denominator: &Denominator) -> TopN {
    hot_classes_on(aggregation, Axis::Class.default_rank(), limit, denominator)
}

/// 热点调用栈（默认 Total 权重）。
#[must_use]
pub fn hot_paths(
    aggregation: &Aggregation,
    tree: &FrameTree,
    limit: usize,
    denominator: &Denominator,
) -> TopN {
    hot_paths_on(
        aggregation,
        tree,
        Axis::Stack.default_rank(),
        limit,
        denominator,
    )
}

/// 原始栈轴的 Top-N：`StackId` 视角，不做路径合并。
///
/// 与 [`hot_paths`] 的分工——那里回答「哪条调用链最热」（同链的多条原始栈已合并），
/// 这里回答「哪一条原始栈观测到的权重最大」。后者是 `tests/golden_aggregation.rs`
/// 里「栈数 == golden `stack_count`」这类对账的直接入口，也是完整栈列表导出的底座。
#[must_use]
pub fn raw_stack_top_n(
    aggregation: &Aggregation,
    limit: usize,
    denominator: &Denominator,
) -> Vec<RawStackRow> {
    let (scale, basis) = scale_for(Rank::TotalWeight, aggregation, denominator);
    let mut rows: Vec<RawStackRow> = aggregation
        .stacks()
        .keys()
        .map(|key| {
            let cell = aggregation
                .stacks()
                .cell(key)
                .expect("keys() 与 cell() 同源");
            RawStackRow {
                stack_id: key.0.as_uuid().to_string(),
                total_weight: cell.total(),
                total_count: cell.total_count(),
                share: Ratio::new(
                    cell.total(),
                    scale,
                    basis.clone(),
                    rank_metric(
                        Rank::TotalWeight,
                        aggregation.scope().context.unit,
                        aggregation.scope().context.semantics,
                    ),
                ),
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        Weight::new(b.total_weight)
            .cmp(&Weight::new(a.total_weight))
            .then_with(|| a.stack_id.cmp(&b.stack_id))
    });
    rows.truncate(limit);
    rows
}

/// 一条原始栈的 Top-N 记录。
#[derive(Debug, Clone, PartialEq)]
pub struct RawStackRow {
    /// 栈标识（UUID 文本；`StackId` 不携带内容，故标签只能到此为止）
    pub stack_id: String,
    /// 该栈贡献的权重
    pub total_weight: f64,
    /// 该栈的观测条数
    pub total_count: u64,
    /// 占比
    pub share: Ratio,
}

/// 一条待排名的候选。
struct Candidate {
    label: String,
    value: f64,
    self_weight: f64,
    total_weight: f64,
    self_count: u64,
    total_count: u64,
    identity: Option<IdentityKind>,
    is_attributable: Option<bool>,
    folded_keys: u64,
    depth: Option<u32>,
    weight_is_exact: bool,
}

/// 堆里的一条：排序键 + 完整候选。
struct HeapItem {
    value: Weight,
    label: String,
    candidate: Candidate,
}

impl PartialEq for HeapItem {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value && self.label == other.label
    }
}

impl Ord for HeapItem {
    /// 「更大 = 更该出局」：权重升序、并列时标签降序。
    ///
    /// 于是 `BinaryHeap<Reverse<HeapItem>>` 的堆顶是 `(权重最小, 标签最大)`，
    /// 恰为 `ORDER_RULE` 的末位。
    fn cmp(&self, other: &Self) -> Ordering {
        self.value
            .cmp(&other.value)
            .then_with(|| other.label.cmp(&self.label))
    }
}

impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Eq for HeapItem {}

/// 线程/方法轴：直接从分片表摊成候选。
fn from_aggregation(
    aggregation: &Aggregation,
    axis: Axis,
    rank: Rank,
    limit: usize,
    denominator: &Denominator,
) -> TopN {
    select(
        aggregation,
        axis,
        rank,
        limit,
        denominator,
        candidates(aggregation, axis),
        aggregation.refusals().entries(),
    )
}

fn candidates(aggregation: &Aggregation, axis: Axis) -> Vec<Candidate> {
    match axis {
        Axis::Thread => aggregation
            .threads()
            .keys()
            .map(|key| {
                let cell = aggregation
                    .threads()
                    .cell(key)
                    .expect("keys() 与 cell() 同源");
                Candidate {
                    label: key.label(),
                    value: 0.0,
                    self_weight: cell.own(),
                    total_weight: cell.total(),
                    self_count: cell.own_count(),
                    total_count: cell.total_count(),
                    identity: None,
                    is_attributable: Some(key.is_attributable()),
                    folded_keys: 1,
                    depth: None,
                    weight_is_exact: cell.weight_is_exact(),
                }
            })
            .collect(),
        Axis::Method => aggregation
            .methods()
            .keys()
            .map(|key| {
                let cell = aggregation
                    .methods()
                    .cell(key)
                    .expect("keys() 与 cell() 同源");
                Candidate {
                    label: key.display().to_string(),
                    value: 0.0,
                    self_weight: cell.own(),
                    total_weight: cell.total(),
                    self_count: cell.own_count(),
                    total_count: cell.total_count(),
                    identity: Some(key.identity()),
                    is_attributable: None,
                    folded_keys: 1,
                    depth: None,
                    weight_is_exact: cell.weight_is_exact(),
                }
            })
            .collect(),
        // 类与调用栈轴各有折叠逻辑，不经此处
        Axis::Class | Axis::Stack => Vec::new(),
    }
}

/// 类轴：把方法格子按派生类名折叠后再排名。
fn hot_classes_on(
    aggregation: &Aggregation,
    rank: Rank,
    limit: usize,
    denominator: &Denominator,
) -> TopN {
    // (self, self_count, total, total_count, folded_keys, all_exact)
    let mut folded: BTreeMap<String, (f64, u64, f64, u64, u64, bool)> = BTreeMap::new();
    for key in aggregation.methods().keys() {
        let cell = aggregation
            .methods()
            .cell(key)
            .expect("keys() 与 cell() 同源");
        // §18.1-5：类名同样只是派生证据，没证据就单列一桶而不是猜一个
        let label = key
            .derived_class()
            .map(str::to_string)
            .unwrap_or_else(|| "<无类名证据>".to_string());
        let slot = folded.entry(label).or_insert((0.0, 0, 0.0, 0, 0, true));
        slot.0 += cell.own();
        slot.1 = slot.1.saturating_add(cell.own_count());
        slot.2 += cell.total();
        slot.3 = slot.3.saturating_add(cell.total_count());
        slot.4 += 1;
        slot.5 &= cell.weight_is_exact();
    }
    let items = folded
        .into_iter()
        .map(
            |(label, (self_weight, self_count, total_weight, total_count, folded_keys, exact))| {
                Candidate {
                    label,
                    value: 0.0,
                    self_weight,
                    total_weight,
                    self_count,
                    total_count,
                    identity: None,
                    is_attributable: None,
                    folded_keys,
                    depth: None,
                    weight_is_exact: exact,
                }
            },
        )
        .collect();
    select(
        aggregation,
        Axis::Class,
        rank,
        limit,
        denominator,
        items,
        aggregation.refusals().entries(),
    )
}

/// 调用栈轴：树节点即一条 root→node 路径。
fn hot_paths_on(
    aggregation: &Aggregation,
    tree: &FrameTree,
    rank: Rank,
    limit: usize,
    denominator: &Denominator,
) -> TopN {
    let labels = path_labels(tree);
    let items = tree
        .nodes()
        .iter()
        .enumerate()
        .map(|(id, node)| Candidate {
            label: labels[id].clone(),
            value: 0.0,
            self_weight: node.own(),
            total_weight: node.total(),
            self_count: node.own_count(),
            total_count: node.total_count(),
            identity: Some(node.key().identity()),
            is_attributable: None,
            folded_keys: 1,
            depth: Some(node.depth()),
            weight_is_exact: node.total_sum().weight_is_exact(),
        })
        .collect();
    select(
        aggregation,
        Axis::Stack,
        rank,
        limit,
        denominator,
        items,
        aggregation.refusals().entries(),
    )
}

/// 一次性算出每个节点的 root→node 路径标签。
///
/// 依赖 `FrameTree` 的建序不变量：**父节点下标恒小于子节点**（`entry()` 只在尾部
/// 追加，子节点在父节点之后创建），因此一趟正向扫描即可，无需回溯或查表。
fn path_labels(tree: &FrameTree) -> Vec<String> {
    let nodes = tree.nodes();
    let mut labels = vec![String::new(); nodes.len()];
    for (id, node) in nodes.iter().enumerate() {
        let display = node.key().display();
        match node.parent().filter(|parent| *parent < id) {
            Some(parent) => {
                labels[id] = format!("{};{}", labels[parent], display);
            }
            None => labels[id] = display.to_string(),
        }
    }
    labels
}

/// 堆选 + 组装的**唯一**实现（四轴共用，保证同序同标签同分母）。
fn select(
    aggregation: &Aggregation,
    axis: Axis,
    rank: Rank,
    limit: usize,
    denominator: &Denominator,
    items: Vec<Candidate>,
    refusals: Vec<(Refusal, u64)>,
) -> TopN {
    let (scale, basis) = scale_for(rank, aggregation, denominator);
    let (cross_scale, cross_basis) = scale_for(rank.opposite(), aggregation, denominator);
    let unit = aggregation.scope().context.unit;
    let semantics = aggregation.scope().context.semantics;
    let metric = rank_metric(rank, unit, semantics);
    let cross_metric = rank_metric(rank.opposite(), unit, semantics);
    // Total 权重占比与排名口径无关，永远是「÷ 全 Profile 权重」那一列（类轴双计只在
    // 这一列上跨过 100%）
    let (inclusive_scale, inclusive_basis) = scale_for(Rank::TotalWeight, aggregation, denominator);
    let inclusive_metric = rank_metric(Rank::TotalWeight, unit, semantics);
    let candidates = items.len();
    let mut heap: BinaryHeap<std::cmp::Reverse<HeapItem>> = BinaryHeap::new();
    if limit > 0 {
        for mut candidate in items {
            candidate.value = pick(rank, &candidate);
            let item = HeapItem {
                value: Weight::new(candidate.value),
                label: candidate.label.clone(),
                candidate,
            };
            heap.push(std::cmp::Reverse(item));
            if heap.len() > limit {
                heap.pop();
            }
        }
    }
    let mut kept: Vec<HeapItem> = heap.into_iter().map(|item| item.0).collect();
    kept.sort_by(|a, b| b.value.cmp(&a.value).then_with(|| a.label.cmp(&b.label)));
    let entries = kept
        .into_iter()
        .map(|item| {
            let candidate = item.candidate;
            let share = Ratio::new(pick(rank, &candidate), scale, basis.clone(), metric);
            let cross_share = Ratio::new(
                pick(rank.opposite(), &candidate),
                cross_scale,
                cross_basis.clone(),
                cross_metric,
            );
            let inclusive_share = Ratio::new(
                candidate.total_weight,
                inclusive_scale,
                inclusive_basis.clone(),
                inclusive_metric,
            );
            Entry {
                value: Weight::new(pick(rank, &candidate)),
                label: candidate.label,
                self_weight: candidate.self_weight,
                self_count: candidate.self_count,
                total_weight: candidate.total_weight,
                total_count: candidate.total_count,
                identity: candidate.identity,
                is_attributable: candidate.is_attributable,
                folded_keys: candidate.folded_keys,
                depth: candidate.depth,
                weight_is_exact: candidate.weight_is_exact,
                rank,
                share,
                inclusive_share,
                cross_share,
            }
        })
        .collect();
    let mut refusals = refusals;
    refusals.sort_by_key(|(reason, _)| *reason);
    TopN {
        axis,
        rank,
        limit,
        entries,
        candidates,
        truncated: candidates > limit,
        basis,
        denominator: scale,
        partial: total_of(&refusals) > 0,
        refusals,
        metric,
        disclosure: axis.disclosure(),
    }
}

fn total_of(entries: &[(Refusal, u64)]) -> u64 {
    entries.iter().map(|(_, count)| *count).sum()
}

/// 按口径取值。
fn pick(rank: Rank, candidate: &Candidate) -> f64 {
    match rank {
        Rank::SelfWeight => candidate.self_weight,
        Rank::TotalWeight => candidate.total_weight,
        Rank::SelfCount => candidate.self_count as f64,
        Rank::TotalCount => candidate.total_count as f64,
    }
}

/// 分母解析：计数口径强制以样本条数为分母（除非调用方已显式声明别的）。
///
/// 这是 §8.4「占比分母显式声明」的落点——若允许拿权重分母去除样本数，
/// 同一行里就会出现「30% 但两边不是同一个量」的数字。
#[must_use]
pub fn scale_for(
    rank: Rank,
    aggregation: &Aggregation,
    denominator: &Denominator,
) -> (f64, String) {
    if rank.is_count() {
        return match denominator {
            Denominator::GrandTotalWeight => (
                aggregation.total().count() as f64,
                "TOTAL_SAMPLE_COUNT".to_string(),
            ),
            other => (other.resolve(aggregation), other.basis()),
        };
    }
    (denominator.resolve(aggregation), denominator.basis())
}

/// 节点标识（转出去，免得调用方为拿 `NodeId` 而 import `metric`）。
pub type PathNodeId = NodeId;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aggregate::Aggregator;
    use crate::context::Scope;
    use jpa_domain::ids::{RecordingId, SampleId, StackId};
    use jpa_domain::profile::{
        Frame, FrameType, Sample, SampleWeight, Stack, StackStatus, ThreadAttribution,
        ThreadReference, WeightSemantics, WeightUnit,
    };
    use jpa_kernel::{QualityState, Timestamp};

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_unix_millis(millis)
    }

    fn counted(value: f64) -> SampleWeight {
        SampleWeight::raw(value, WeightUnit::Count, WeightSemantics::SampleCount)
    }

    fn fixture(path: &[&str], weight: f64) -> (Stack, Sample) {
        let recording = RecordingId::new();
        let mut stack = Stack::new(StackId::new(), recording, path.len() as u32);
        stack.stack_status = StackStatus::Complete;
        for (index, name) in path.iter().enumerate() {
            let mut frame = Frame::new(*name, index as u32, FrameType::MethodFrame);
            frame.symbol_name = Some((*name).to_string());
            stack.push_frame(frame);
        }
        let mut sample = Sample::new(
            SampleId::new(),
            recording,
            at(1_700_000_000_000),
            counted(weight),
            "collapsed",
        )
        .expect("必填四项");
        sample.stack_reference = Some(stack.stack_id);
        sample.attribution = ThreadAttribution::Direct;
        sample.sample_quality = QualityState::Observed;
        (stack, sample)
    }

    /// 给样本挂线程身份（线程轴的用例需要，缺了会落进「身份缺失」桶）。
    fn on_thread(sample: &mut Sample, identity: &str) {
        sample.thread_reference = Some(ThreadReference {
            jvm_thread_identity: Some(identity.to_string()),
            os_thread_identity: None,
            thread_name: Some(format!("thread-{identity}")),
            thread_id: Some(1),
            thread_lifecycle: Some("run".to_string()),
            thread_type: None,
        });
    }

    /// 一批「栈路径 + 权重」→ 聚合结果 + inclusive 树（两视图同源）。
    fn built(paths: &[(&[&str], f64)]) -> (Aggregation, FrameTree) {
        let mut aggregator = Aggregator::new(ProfileType::CpuSampling, 0);
        let mut tree = FrameTree::new(ProfileType::CpuSampling);
        for (path, weight) in paths {
            let (stack, sample) = fixture(path, *weight);
            aggregator.absorb(&stack, &sample).expect("吸收");
            tree.absorb(&stack, &sample).expect("建树");
        }
        tree.sort();
        (aggregator.finish().expect("有数据"), tree)
    }

    fn grand() -> Denominator {
        Denominator::GrandTotalWeight
    }

    /// 全排序参考实现：`(值降序, 标签升序)`。
    fn reference_order(aggregation: &Aggregation, rank: Rank, limit: usize) -> Vec<(f64, String)> {
        let mut all: Vec<(f64, String)> = aggregation
            .methods()
            .keys()
            .map(|key| {
                let cell = aggregation.methods().cell(key).expect("同源");
                let value = match rank {
                    Rank::SelfWeight => cell.own(),
                    Rank::TotalWeight => cell.total(),
                    Rank::SelfCount => cell.own_count() as f64,
                    Rank::TotalCount => cell.total_count() as f64,
                };
                (value, key.display().to_string())
            })
            .collect();
        all.sort_by(|a, b| {
            Weight::new(b.0)
                .cmp(&Weight::new(a.0))
                .then_with(|| a.1.cmp(&b.1))
        });
        all.truncate(limit);
        all
    }

    #[test]
    fn heap_matches_a_full_sort() {
        // 20 个方法键、权重故意重复，才能同时压到「堆的淘汰」与「次键排序」两条路径
        let paths: [(&[&str], f64); 20] = [
            (&["m", "f01"], 5.0),
            (&["m", "f02"], 5.0),
            (&["m", "f03"], 4.0),
            (&["m", "f04"], 4.0),
            (&["m", "f05"], 3.0),
            (&["m", "f06"], 3.0),
            (&["m", "f07"], 3.0),
            (&["m", "f08"], 2.0),
            (&["m", "f09"], 2.0),
            (&["m", "f10"], 2.0),
            (&["m", "f11"], 1.0),
            (&["m", "f12"], 1.0),
            (&["m", "f13"], 1.0),
            (&["m", "f14"], 1.0),
            (&["m", "f15"], 0.5),
            (&["m", "f16"], 0.5),
            (&["m", "f17"], 0.5),
            (&["m", "f18"], 0.25),
            (&["m", "f19"], 0.25),
            (&["m", "f20"], 0.25),
        ];
        let mut aggregator = Aggregator::new(ProfileType::CpuSampling, 0);
        for (path, weight) in &paths {
            let (stack, sample) = fixture(path, *weight);
            aggregator.absorb(&stack, &sample).expect("吸收");
        }
        let aggregation = aggregator.finish().expect("有数据");
        for limit in [1usize, 3, 7, 19, 20, 40] {
            let top = hotspots_on(
                &aggregation,
                &FrameTree::new(ProfileType::CpuSampling),
                Axis::Method,
                Rank::SelfWeight,
                limit,
                &grand(),
            );
            let expected = reference_order(&aggregation, Rank::SelfWeight, limit);
            let got: Vec<(f64, String)> = top
                .entries
                .iter()
                .map(|entry| (entry.value.get(), entry.label.clone()))
                .collect();
            assert_eq!(got, expected, "堆选与全排序必须在 limit={limit} 下逐条相同");
        }
    }

    #[test]
    fn top_n_flags_truncation_and_dropped_count() {
        let (aggregation, tree) = built(&[
            (&["main", "a"], 10.0),
            (&["main", "b"], 5.0),
            (&["main", "c"], 3.0),
        ]);
        let top = hotspots_on(
            &aggregation,
            &tree,
            Axis::Method,
            Rank::SelfWeight,
            2,
            &grand(),
        );
        assert_eq!(top.candidates, 4, "main 也是一个方法键");
        assert!(top.truncated);
        assert_eq!(top.dropped(), 2);
        assert_eq!(top.limit, 2);
        assert_eq!(
            top.entries
                .iter()
                .map(|e| e.label.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );
    }

    #[test]
    fn zero_limit_keeps_nothing_but_still_reports_candidates() {
        let (aggregation, tree) = built(&[(&["main", "a"], 10.0)]);
        let top = hotspots_on(
            &aggregation,
            &tree,
            Axis::Method,
            Rank::SelfWeight,
            0,
            &grand(),
        );
        assert!(top.entries.is_empty());
        assert_eq!(top.candidates, 2);
        assert!(top.truncated, "limit=0 也是截断，不许伪装成「没有数据」");
    }

    #[test]
    fn ties_break_by_label_ascending() {
        let (aggregation, tree) = built(&[
            (&["main", "zeta"], 4.0),
            (&["main", "alpha"], 4.0),
            (&["main", "mid"], 4.0),
        ]);
        let top = hotspots_on(
            &aggregation,
            &tree,
            Axis::Method,
            Rank::SelfWeight,
            3,
            &grand(),
        );
        assert_eq!(
            top.entries
                .iter()
                .map(|e| e.label.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "mid", "zeta"],
            "并列权重的顺序必须是键升序，否则跨轮对账会出现假差异"
        );
    }

    #[test]
    fn default_rank_differs_per_axis() {
        assert_eq!(Axis::Thread.default_rank(), Rank::TotalWeight);
        assert_eq!(Axis::Method.default_rank(), Rank::SelfWeight);
        assert_eq!(Axis::Class.default_rank(), Rank::SelfWeight);
        assert_eq!(Axis::Stack.default_rank(), Rank::TotalWeight);
        assert_eq!(Axis::ALL.len(), 4, "§13.3 四类热点");
        assert_eq!(Rank::ALL.len(), 4);
        for axis in Axis::ALL {
            assert!(
                !axis.disclosure().is_empty(),
                "{} 必须带口径声明",
                axis.label()
            );
        }
    }

    #[test]
    fn method_axis_ranks_on_self_not_total() {
        // `root` 的 Total 最大，但热点方法必须按 Self 排——否则整张表只会给出根帧
        let (aggregation, tree) = built(&[(&["root", "hot"], 9.0), (&["root", "cold"], 1.0)]);
        let top = hot_methods(&aggregation, 5, &grand());
        assert_eq!(top.rank, Rank::SelfWeight);
        assert_eq!(top.entries[0].label, "hot");
        assert_eq!(top.entries[0].self_weight, 9.0);
        assert_eq!(top.entries[0].total_weight, 9.0);
        // 同一个数据按 Total 排就是另一张表
        let by_total = hotspots_on(
            &aggregation,
            &tree,
            Axis::Method,
            Rank::TotalWeight,
            5,
            &grand(),
        );
        assert_eq!(by_total.entries[0].label, "root");
    }

    #[test]
    fn class_axis_folds_methods_and_flags_double_counting() {
        let (aggregation, _tree) = built(&[
            (&["com.Foo#a", "com.Foo#b", "tail"], 6.0),
            (&["other#c"], 4.0),
        ]);
        let top = hot_classes(&aggregation, 5, &grand());
        assert_eq!(top.axis, Axis::Class);
        // com.Foo 折进两个方法键 → Total 双计，必须打标
        let foo = top
            .entries
            .iter()
            .find(|entry| entry.label == "com.Foo")
            .expect("com.Foo 应在表内");
        assert_eq!(foo.folded_keys, 2);
        assert!(foo.is_total_inflated());
        assert_eq!(foo.self_weight, 0.0, "com.Foo 不是任何栈的叶子");
        assert_eq!(foo.total_weight, 12.0, "两个帧各计一次");
        // 排名用 Self，因此叶子所在的「无类名证据」桶才是第一
        assert_eq!(top.entries[0].label, "<无类名证据>");
        // `tail` 没有分隔符 → 不猜类名，全部归进证据缺失桶而不是凭空造一个标签
        assert!(!top.entries.iter().any(|entry| entry.label == "tail"));
        // 类轴合计 Self == 全 Profile 权重（Total 则不等，正是双计的证据）
        let self_sum: f64 = top.entries.iter().map(|entry| entry.self_weight).sum();
        assert!(
            (self_sum - aggregation.total_weight()).abs() <= f64::EPSILON,
            "Σ Self 必须守恒：{self_sum} vs {}",
            aggregation.total_weight()
        );
        let total_sum: f64 = top.entries.iter().map(|entry| entry.total_weight).sum();
        assert!(total_sum > aggregation.total_weight());
        // 12 / 10 = 120%：双计在 Total 占比列上跨过 100%，表里必须把信号揪出来
        assert!(!foo.share.is_out_of_range(), "Self 侧永远不越界");
        assert!(foo.inclusive_share.is_out_of_range());
        assert_eq!(foo.inclusive_share.text(), "120.00%");
        assert!(top.has_out_of_range_share());
        assert!(top
            .lines()
            .iter()
            .any(|line| line.contains("Total 占比 120.00%")));
    }

    #[test]
    fn path_axis_labels_carry_root_to_node_chain() {
        let (aggregation, tree) = built(&[(&["main", "a", "leaf"], 7.0), (&["main", "b"], 2.0)]);
        let top = hot_paths(&aggregation, &tree, 10, &grand());
        assert_eq!(top.axis, Axis::Stack);
        let labels: Vec<&str> = top.entries.iter().map(|e| e.label.as_str()).collect();
        assert!(
            labels.contains(&"main;a;leaf"),
            "路径标签必须是 root→node 全链，实际 {labels:?}"
        );
        assert!(labels.contains(&"main"));
        // 深度随链长给出，热点链排序按 Total
        let deepest = top
            .entries
            .iter()
            .find(|entry| entry.label == "main;a;leaf")
            .expect("链应在表内");
        // 深度按根为 0，所以下标 2 就是三级链的末端
        assert_eq!(deepest.depth, Some(2));
        assert_eq!(deepest.total_weight, 7.0);
        assert_eq!(top.entries[0].label, "main", "main 的 Total 是 9，排第一");
    }

    #[test]
    fn raw_stack_axis_lists_distinct_stacks_for_conservation_checks() {
        let (aggregation, _) = built(&[
            (&["main", "a"], 7.0),
            (&["main", "b"], 2.0),
            (&["main", "a"], 1.0),
        ]);
        let rows = raw_stack_top_n(&aggregation, 10, &grand());
        assert_eq!(rows.len(), 3, "每条原始栈各一行，不做路径合并");
        assert_eq!(
            rows.iter().map(|row| row.total_weight).collect::<Vec<_>>(),
            vec![7.0, 2.0, 1.0]
        );
        // 截断语义与 TopN 一致
        assert_eq!(raw_stack_top_n(&aggregation, 2, &grand()).len(), 2);
        // 栈 id 是 UUID 文本，足以定位但不含内容——模块头已声明这一点
        assert_eq!(rows[0].stack_id.matches('-').count(), 4);
    }

    #[test]
    fn thread_axis_uses_identity_and_discloses_missing_attribution() {
        let mut aggregator = Aggregator::new(ProfileType::CpuSampling, 0);
        let (stack, mut sample) = fixture(&["main", "busy"], 8.0);
        on_thread(&mut sample, "tid-1");
        aggregator.absorb(&stack, &sample).expect("吸收");
        // 声称 Direct 归属却没有线程引用 → 单独成桶，不并进 tid-1
        let (stack2, sample2) = fixture(&["main", "idle"], 3.0);
        aggregator.absorb(&stack2, &sample2).expect("吸收");
        let aggregation = aggregator.finish().expect("有数据");
        let top = hot_threads(&aggregation, 5, &grand());
        assert_eq!(top.rank, Rank::TotalWeight);
        assert_eq!(top.entries.len(), 2);
        assert_eq!(top.entries[0].label, "jvm:tid-1");
        assert_eq!(top.entries[0].is_attributable, Some(true));
        assert_eq!(top.entries[1].label, "线程身份缺失");
        assert_eq!(
            top.entries[1].is_attributable,
            Some(false),
            "线程名永不做键，缺失身份必须可见而不是混入具名线程"
        );
        assert!(top.lines().iter().any(|line| line.contains("线程身份缺失")));
    }

    #[test]
    fn count_rank_switches_both_metric_and_basis() {
        let (aggregation, tree) = built(&[
            (&["main", "a"], 10.0),
            (&["main", "b"], 10.0),
            (&["main", "c"], 1.0),
        ]);
        // 权重口径：分母是合计权重 21，三条各占其 Self
        let by_weight = hotspots_on(
            &aggregation,
            &tree,
            Axis::Method,
            Rank::SelfWeight,
            3,
            &grand(),
        );
        assert_eq!(by_weight.basis, "TOTAL_WEIGHT");
        assert_eq!(by_weight.denominator, 21.0);
        // 计数口径：分母必须换成样本条数 3，否则「33%」两边不是同一个量
        let by_count = hotspots_on(
            &aggregation,
            &tree,
            Axis::Method,
            Rank::SelfCount,
            3,
            &grand(),
        );
        assert_eq!(by_count.basis, "TOTAL_SAMPLE_COUNT");
        assert_eq!(by_count.denominator, 3.0);
        assert_eq!(by_count.rank, Rank::SelfCount);
        for entry in &by_count.entries {
            assert_eq!(entry.share.metric, ProfileMetric::SelfSampleCount);
            assert_eq!(entry.cross_share.metric, ProfileMetric::SelfWeight);
        }
    }

    #[test]
    fn declared_denominator_is_carried_into_every_entry() {
        let (aggregation, tree) = built(&[(&["main", "a"], 10.0), (&["main", "b"], 10.0)]);
        let denominator = Denominator::Declared {
            value: 40.0,
            label: "采样期间实际 CPU 时间".to_string(),
        };
        let top = hotspots_on(
            &aggregation,
            &tree,
            Axis::Method,
            Rank::SelfWeight,
            2,
            &denominator,
        );
        assert_eq!(top.basis, "DECLARED:采样期间实际 CPU 时间");
        assert_eq!(top.denominator, 40.0);
        assert_eq!(top.entries[0].share.basis, top.basis);
        assert_eq!(top.entries[0].share.text(), "25.00%");
    }

    #[test]
    fn zero_denominator_yields_na_not_zero_percent() {
        let (aggregation, tree) = built(&[(&["main", "a"], 10.0)]);
        let top = hotspots_on(
            &aggregation,
            &tree,
            Axis::Method,
            Rank::SelfWeight,
            1,
            &Denominator::Declared {
                value: 0.0,
                label: "空窗口".to_string(),
            },
        );
        let entry = &top.entries[0];
        assert!(entry.share.value().is_none(), "分母 0 必须给「不可计算」");
        assert!(entry.share.text().starts_with("n/a"));
        assert!(!entry.share.text().contains("0.00%"));
    }

    #[test]
    fn refusals_make_results_partial() {
        let mut aggregator = Aggregator::new(ProfileType::CpuSampling, 0);
        let (stack, sample) = fixture(&["main", "a"], 5.0);
        aggregator.absorb(&stack, &sample).expect("吸收");
        // 同单位同语义但 NaN：`SampleWeight::is_valid()` 放行，本层必须拦下并进账面
        let (bad_stack, bad_sample) = fixture(&["main", "b"], f64::NAN);
        assert!(
            aggregator.absorb(&bad_stack, &bad_sample).is_err(),
            "NaN 权重必须被拒"
        );
        let aggregation = aggregator.finish().expect("有数据");
        let mut tree = FrameTree::new(ProfileType::CpuSampling);
        tree.absorb(&stack, &sample).expect("建树");
        tree.sort();
        let top = hotspots(&aggregation, &tree, 5, &grand());
        assert!(top.methods.partial, "有被拒样本就必须标 Partial");
        assert!(top.is_partial());
        assert_eq!(top.methods.refusals, vec![(Refusal::NotFinite, 1)]);
        assert_eq!(top.methods.refused_total(), 1);
        // NaN 没进任何格子：b 键根本不存在
        assert!(!top.methods.entries.iter().any(|e| e.label == "b"));
        // Partial 声明必须出现在报告正文里，而不是只在结构体字段里
        assert!(top
            .methods
            .lines()
            .iter()
            .any(|line| line.contains("Partial") && line.contains("被拒绝")));
    }

    #[test]
    fn caveat_and_metric_text_come_from_domain_verbatim() {
        let (aggregation, tree) = built(&[(&["main", "a"], 10.0)]);
        for axis in Axis::ALL {
            let top = hotspots_on(&aggregation, &tree, axis, axis.default_rank(), 3, &grand());
            for entry in &top.entries {
                assert_eq!(
                    entry.caveat(),
                    entry.share.metric.caveat(),
                    "{} 轴的 caveat 必须是 domain 原文",
                    axis.label()
                );
                assert!(!entry.caveat().is_empty());
            }
            let text = top.lines().join("\n");
            assert!(
                text.contains(top.disclosure),
                "{} 轴缺口径声明",
                axis.label()
            );
        }
    }

    #[test]
    fn rank_metric_follows_weight_semantics() {
        assert_eq!(
            rank_metric(
                Rank::SelfWeight,
                WeightUnit::Nanosecond,
                WeightSemantics::CpuTimeEstimate
            ),
            ProfileMetric::SelfCpuTime
        );
        assert_eq!(
            rank_metric(
                Rank::TotalWeight,
                WeightUnit::Nanosecond,
                WeightSemantics::CpuTimeEstimate
            ),
            ProfileMetric::TotalCpuTime
        );
        assert_eq!(
            rank_metric(
                Rank::TotalWeight,
                WeightUnit::Millisecond,
                WeightSemantics::WallTimeEstimate
            ),
            ProfileMetric::TotalWallTime
        );
        // 计数口径与单位无关，绝不因为「单位是纳秒」就声称是时间
        assert_eq!(
            rank_metric(
                Rank::SelfCount,
                WeightUnit::Nanosecond,
                WeightSemantics::CpuTimeEstimate
            ),
            ProfileMetric::SelfSampleCount
        );
        assert_eq!(
            rank_metric(
                Rank::SelfWeight,
                WeightUnit::Count,
                WeightSemantics::SampleCount
            ),
            ProfileMetric::SelfWeight
        );
    }

    #[test]
    fn name_only_method_keys_are_marked_as_such() {
        // collapsed 的帧只有符号名 ⇒ NameOnly，报告不许声称「这是同一个方法」
        let (aggregation, tree) = built(&[(&["main", "run"], 4.0)]);
        let top = hot_methods(&aggregation, 5, &grand());
        let run = top
            .entries
            .iter()
            .find(|entry| entry.label == "run")
            .expect("run 应在表内");
        assert_eq!(run.identity, Some(IdentityKind::NameOnly));
        assert!(!IdentityKind::NameOnly.may_claim_same_method());
        assert!(top.lines().iter().any(|line| line.contains("身份档位")));
        // 同一条数据在栈轴上也带档位
        let paths = hot_paths(&aggregation, &tree, 5, &grand());
        assert_eq!(paths.entries[0].identity, Some(IdentityKind::NameOnly));
    }

    #[test]
    fn weight_is_exact_flows_down_to_entries() {
        // 非整数权重 ⇒ 逐位不可复现，必须在行里标出来（火焰图宽度不受影响）
        let (aggregation, _tree) = built(&[(&["main", "a"], 2.5), (&["main", "b"], 1.0)]);
        assert!(!aggregation.weight_is_exact());
        let top = hot_methods(&aggregation, 5, &grand());
        let a = top
            .entries
            .iter()
            .find(|entry| entry.label == "a")
            .expect("a 应在表内");
        assert!(!a.weight_is_exact);
        assert!(top.lines().iter().any(|line| line.contains("浮点末位")));
        // 整数权重侧则是精确的
        let (exact, _) = built(&[(&["main", "a"], 3.0)]);
        assert!(exact.weight_is_exact());
        assert!(hot_methods(&exact, 5, &grand()).entries[0].weight_is_exact);
    }

    #[test]
    fn hotspots_bundle_exposes_every_axis_and_totals() {
        let (aggregation, tree) = built(&[
            (&["com.App#main", "com.App#a", "com.Foo#x"], 9.0),
            (&["com.App#main", "com.Bar#b"], 1.0),
        ]);
        let top = hotspots(&aggregation, &tree, 1, &grand());
        assert_eq!(top.profile_type, ProfileType::CpuSampling);
        assert_eq!(top.observed, 2);
        assert_eq!(top.absorbed, 2);
        assert!(top.weight_is_exact);
        assert!(!top.is_partial());
        for axis in Axis::ALL {
            let table = top.of(axis);
            assert_eq!(table.axis, axis);
            assert!(table.entries.len() <= 1, "{:?} 应被截到 1 条", axis);
            assert_eq!(table.rank, axis.default_rank());
        }
        // 线程轴只有一个桶（无身份），本来就不该标截断
        assert_eq!(top.of(Axis::Thread).entries[0].label, "线程身份缺失");
        assert!(!top.of(Axis::Thread).truncated);
        assert!(top.of(Axis::Thread).disclosure.contains("线程名只做展示"));
        // 其余三轴都有多个候选，limit=1 就是截断
        for axis in [Axis::Method, Axis::Class, Axis::Stack] {
            assert!(top.of(axis).candidates > 1);
            assert!(top.of(axis).truncated);
        }
        assert!(top.is_truncated());
        // 类轴：com.App / com.Foo / com.Bar（`com.App#main` 在两条栈里只算一个方法键）
        assert_eq!(top.of(Axis::Class).candidates, 3);
        assert_eq!(top.of(Axis::Method).candidates, 4);
        assert_eq!(top.of(Axis::Stack).candidates, 4);
    }

    #[test]
    fn empty_limit_and_empty_aggregation_do_not_panic() {
        // 一条都没吸收时 `finish()` 返回 None，本层根本拿不到 Aggregation；
        // 这里覆盖的是「有数据但树是空的」与「limit 大于候选数」两个边界
        let (aggregation, _) = built(&[(&["main"], 1.0)]);
        let empty = FrameTree::new(ProfileType::CpuSampling);
        let scope = Scope::of(&fixture(&["main"], 1.0).1, ProfileType::CpuSampling).expect("口径");
        assert_eq!(scope.context.profile_type, ProfileType::CpuSampling);
        let top = hotspots_on(
            &aggregation,
            &empty,
            Axis::Stack,
            Rank::TotalWeight,
            5,
            &grand(),
        );
        assert!(top.entries.is_empty());
        assert_eq!(top.candidates, 0);
        assert!(!top.truncated, "没有候选不是截断");
        assert_eq!(top.denominator, 1.0);
        // limit 大于候选数 ⇒ 全给且不标截断
        let all = hotspots_on(
            &aggregation,
            &empty,
            Axis::Method,
            Rank::SelfWeight,
            99,
            &grand(),
        );
        assert_eq!(all.entries.len(), 1);
        assert!(!all.truncated);
    }
}
