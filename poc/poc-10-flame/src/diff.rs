//! §13.3 Differential Flame Graph，前置 §12.3 可比性四态。
//!
//! 本模块存在的唯一理由是把「差分基线必须具有可比性」（§13.4 第 5 条）做成
//! **类型上绕不过去**的一步：[`diff_tree`] 的第一个参数就是 [`Comparability`]，
//! 判定不过 ⇒ 连返回类型都拿不到，只拿到一句结论。任何「先算数字再补注释」
//! 的写法在这里根本编译不出来。
//!
//! 分级依据（JPA-02-003 §12.3 的 11 个差异轴 + §12.4 的 5 种归一化策略）：
//!
//! | 差异轴 | 落点 |
//! |---|---|
//! | Profile Type / 权重单位 / 权重语义 / 类型未判定 | `NOT_COMPARABLE` |
//! | 采样频率（周期）/ 采样窗口 | `NORMALIZATION_REQUIRED`（给了显式分母才放行） |
//! | CPU 架构 / Capacity / JDK / JVM 参数 / 应用版本 / 负载 / 采集器 / 栈展开与符号能力 | `COMPARABLE_WITH_WARNING` |
//! | 全部一致 | `COMPARABLE` |

use serde::Serialize;

use poc_05_profile::model::{ProfileType, WeightSemantics, WeightUnit};

use crate::aggregate::Node;

/// §12.3 四态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum ComparabilityVerdict {
    Comparable,
    ComparableWithWarning,
    NormalizationRequired,
    NotComparable,
}

impl ComparabilityVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Comparable => "COMPARABLE",
            Self::ComparableWithWarning => "COMPARABLE_WITH_WARNING",
            Self::NormalizationRequired => "NORMALIZATION_REQUIRED",
            Self::NotComparable => "NOT_COMPARABLE",
        }
    }

    /// 是否允许**不带归一化**直接出差分数字。
    pub fn allows_raw_diff(self) -> bool {
        matches!(self, Self::Comparable | Self::ComparableWithWarning)
    }
}

/// §12.3 的差异轴。机器可读名同时是 golden 表里 `reasons:` 的词表。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ComparisonDimension {
    CpuArch,
    CpuCapacity,
    JdkVersion,
    JvmArgs,
    AppVersion,
    Load,
    SamplingFrequency,
    Collector,
    ProfileType,
    WeightSemantics,
    SamplingWindow,
    UnwindAndSymbolization,
}

impl ComparisonDimension {
    pub fn key(self) -> &'static str {
        match self {
            Self::CpuArch => "cpu_arch",
            Self::CpuCapacity => "cpu_capacity",
            Self::JdkVersion => "jdk_version",
            Self::JvmArgs => "jvm_args",
            Self::AppVersion => "app_version",
            Self::Load => "load",
            Self::SamplingFrequency => "sampling_frequency",
            Self::Collector => "collector",
            Self::ProfileType => "profile_type",
            Self::WeightSemantics => "weight_unit",
            Self::SamplingWindow => "sampling_window",
            Self::UnwindAndSymbolization => "unwind_symbolization",
        }
    }
}

/// 参与可比性判定的两侧声明。缺字段一律用 `None`——**缺证据本身就是差异**。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct ProfileContext {
    pub id: String,
    pub profile_type: Option<ProfileType>,
    pub unit: Option<WeightUnit>,
    pub semantics: Option<WeightSemantics>,
    pub period_ns: Option<u64>,
    pub window_ms: Option<u64>,
    pub cpu_arch: Option<String>,
    pub cpu_capacity: Option<String>,
    pub jdk_version: Option<String>,
    pub jvm_args_digest: Option<String>,
    pub app_version: Option<String>,
    pub load_label: Option<String>,
    pub collector: Option<String>,
    pub unwind_capability: Option<String>,
}

/// 一条差异轴的证据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffReason {
    pub dimension: &'static str,
    pub detail: String,
    /// `blocker` / `normalize` / `warning`
    pub severity: &'static str,
}

/// 一次可比性判定的完整产物：结论 + 轴 + 建议的归一化策略。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Comparability {
    pub baseline: String,
    pub target: String,
    pub verdict: ComparabilityVerdict,
    pub reasons: Vec<DiffReason>,
    /// `NORMALIZATION_REQUIRED` 时必须选一个（§12.4「归一化必须具有明确的分母及其来源」）。
    pub suggested_normalization: Option<NormalizationStrategy>,
    /// 置信度：`1.0 - 未知轴占比`。差分结论要带它，不能只带数字。
    pub confidence: f64,
}

/// §12.4 归一化策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum NormalizationStrategy {
    /// 按采样时长：分母 = 窗口毫秒
    BySamplingDuration,
    /// 按请求数
    ByRequestCount,
    /// 按吞吐量
    ByThroughput,
    /// 按有效 CPU Capacity
    ByEffectiveCpuCapacity,
    /// 按业务操作数量
    ByBusinessOperation,
}

impl NormalizationStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BySamplingDuration => "BY_SAMPLING_DURATION",
            Self::ByRequestCount => "BY_REQUEST_COUNT",
            Self::ByThroughput => "BY_THROUGHPUT",
            Self::ByEffectiveCpuCapacity => "BY_EFFECTIVE_CPU_CAPACITY",
            Self::ByBusinessOperation => "BY_BUSINESS_OPERATION",
        }
    }

    /// 分母来源的书面声明（缺来源即不可用）。
    pub fn denominator_source(self) -> &'static str {
        match self {
            Self::BySamplingDuration => "ProfileSession.window / Recording 时长",
            Self::ByRequestCount => "外部请求计数（Profile 之外必须提供）",
            Self::ByThroughput => "外部吞吐量指标（Profile 之外必须提供）",
            Self::ByEffectiveCpuCapacity => "运行环境 CPU Capacity 声明",
            Self::ByBusinessOperation => "外部业务操作计数（Profile 之外必须提供）",
        }
    }
}

fn opt_str(a: &Option<String>, b: &Option<String>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => x == y,
        // 两侧都未知 = 无差异证据；一侧未知 = 无法排除差异（记 warning）
        (None, None) => true,
        _ => false,
    }
}

/// 判定两份 Profile 的可比性。**差分唯一入口**。
pub fn compare(baseline: &ProfileContext, target: &ProfileContext) -> Comparability {
    let mut reasons: Vec<DiffReason> = Vec::new();
    let mut unknown = 0usize;
    let mut axes = 0usize;

    // —— blocker 级：语义不同 ⇒ 数字没有共同含义
    axes += 1;
    match (baseline.profile_type, target.profile_type) {
        (None, _) | (_, None) => {
            unknown += 1;
            reasons.push(DiffReason {
                dimension: ComparisonDimension::ProfileType.key(),
                detail: "至少一侧 Profile 类型未判定，任何占比数字都不成立".into(),
                severity: "blocker",
            });
        }
        (Some(a), Some(b)) if a != b => {
            reasons.push(DiffReason {
                dimension: ComparisonDimension::ProfileType.key(),
                detail: format!("CPU Profile 与 Wall-clock Profile 必须分开：{a:?} vs {b:?}"),
                severity: "blocker",
            });
        }
        (Some(_), Some(_)) => {}
    }
    axes += 1;
    if baseline.unit != target.unit || baseline.semantics != target.semantics {
        if baseline.unit.is_none() || target.unit.is_none() {
            unknown += 1;
        }
        reasons.push(DiffReason {
            dimension: ComparisonDimension::WeightSemantics.key(),
            detail: format!(
                "权重单位/语义不一致：{:?}/{:?} vs {:?}/{:?}",
                baseline.unit, baseline.semantics, target.unit, target.semantics
            ),
            severity: "blocker",
        });
    }

    // —— normalize 级：可比但必须显式声明分母
    axes += 1;
    if baseline.period_ns.is_some()
        && target.period_ns.is_some()
        && baseline.period_ns != target.period_ns
    {
        reasons.push(DiffReason {
            dimension: ComparisonDimension::SamplingFrequency.key(),
            detail: format!(
                "采样周期不同（{}ns vs {}ns），原始 Sample Count 不可直接比较",
                baseline.period_ns.unwrap_or(0),
                target.period_ns.unwrap_or(0)
            ),
            severity: "normalize",
        });
    }
    axes += 1;
    if baseline.window_ms.is_some()
        && target.window_ms.is_some()
        && baseline.window_ms != target.window_ms
    {
        reasons.push(DiffReason {
            dimension: ComparisonDimension::SamplingWindow.key(),
            detail: format!(
                "采样窗口不同（{}ms vs {}ms）",
                baseline.window_ms.unwrap_or(0),
                target.window_ms.unwrap_or(0)
            ),
            severity: "normalize",
        });
    }

    // —— warning 级：不阻断，但结论要带保留
    let mut warn =
        |dim: ComparisonDimension, a: &Option<String>, b: &Option<String>, label: &str| {
            axes += 1;
            if !opt_str(a, b) {
                if a.is_none() || b.is_none() {
                    unknown += 1;
                }
                reasons.push(DiffReason {
                    dimension: dim.key(),
                    detail: format!(
                        "{label} 不同或未记录：{} vs {}",
                        a.clone().unwrap_or_default(),
                        b.clone().unwrap_or_default()
                    ),
                    severity: "warning",
                });
            }
        };
    warn(
        ComparisonDimension::CpuArch,
        &baseline.cpu_arch,
        &target.cpu_arch,
        "CPU 架构",
    );
    warn(
        ComparisonDimension::CpuCapacity,
        &baseline.cpu_capacity,
        &target.cpu_capacity,
        "CPU Capacity",
    );
    warn(
        ComparisonDimension::JdkVersion,
        &baseline.jdk_version,
        &target.jdk_version,
        "JDK 版本",
    );
    warn(
        ComparisonDimension::JvmArgs,
        &baseline.jvm_args_digest,
        &target.jvm_args_digest,
        "JVM 参数",
    );
    warn(
        ComparisonDimension::AppVersion,
        &baseline.app_version,
        &target.app_version,
        "应用版本",
    );
    warn(
        ComparisonDimension::Load,
        &baseline.load_label,
        &target.load_label,
        "负载",
    );
    warn(
        ComparisonDimension::Collector,
        &baseline.collector,
        &target.collector,
        "采集器",
    );
    warn(
        ComparisonDimension::UnwindAndSymbolization,
        &baseline.unwind_capability,
        &target.unwind_capability,
        "栈展开与符号解析能力",
    );

    let blocker = reasons.iter().any(|r| r.severity == "blocker");
    let normalize = reasons.iter().any(|r| r.severity == "normalize");
    let warning = !reasons.is_empty();
    let verdict = if blocker {
        ComparabilityVerdict::NotComparable
    } else if normalize {
        ComparabilityVerdict::NormalizationRequired
    } else if warning {
        ComparabilityVerdict::ComparableWithWarning
    } else {
        ComparabilityVerdict::Comparable
    };
    let suggested_normalization = matches!(verdict, ComparabilityVerdict::NormalizationRequired)
        .then_some(NormalizationStrategy::BySamplingDuration);

    Comparability {
        baseline: baseline.id.clone(),
        target: target.id.clone(),
        verdict,
        reasons,
        suggested_normalization,
        confidence: if axes == 0 {
            0.0
        } else {
            1.0 - (unknown as f64 / axes as f64)
        },
    }
}

/// 单个差异节点的判定档（着色枚举，宽度另说）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum DiffStatus {
    /// 基线不存在该路径（基线为零）
    Added,
    /// 目标不存在该路径
    Removed,
    /// 相对变化 < 5%
    Similar,
    Increased,
    Decreased,
}

impl DiffStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "ADDED",
            Self::Removed => "REMOVED",
            Self::Similar => "SIMILAR",
            Self::Increased => "INCREASED",
            Self::Decreased => "DECREASED",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiffNode {
    pub key: String,
    pub depth: usize,
    pub base_total: f64,
    pub target_total: f64,
    pub delta: f64,
    /// 基线为零时**没有**百分比含义，必须 `None` 而不是 `inf`/`0`
    pub delta_pct: Option<f64>,
    pub status: DiffStatus,
    pub children: Vec<DiffNode>,
}

/// 差分树。**只有过判定才会存在**——`NOT_COMPARABLE` 拿不到这个类型。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiffTree {
    pub comparability: Comparability,
    pub normalization: Option<&'static str>,
    /// 归一化分母（策略 + 数值 + 来源），`NORMALIZATION_REQUIRED` 时必填
    pub norm_denom: Option<(String, f64, String)>,
    pub root: DiffNode,
    pub nodes: usize,
    pub added: usize,
    pub removed: usize,
    /// 被拒绝出数的次数留痕（负例证据）
    pub refused: Vec<String>,
}

/// 差分入口。判定不过 ⇒ 返回 `Err(结论)`，**不出任何数字**。
pub fn diff_tree(
    comparability: &Comparability,
    base: &Node,
    target: &Node,
    normalization: Option<NormalizationStrategy>,
    base_denom: f64,
    target_denom: f64,
) -> Result<DiffTree, String> {
    let strict = |why: String| {
        Err(format!(
            "{}（{}）：{why}",
            comparability.verdict.as_str(),
            comparability
                .reasons
                .iter()
                .map(|r| r.dimension)
                .collect::<Vec<_>>()
                .join(",")
        ))
    };
    if comparability.verdict == ComparabilityVerdict::NotComparable {
        return strict("基线不具备可比性，只出结论不出数字".into());
    }
    let (norm_label, norm_denom) =
        if comparability.verdict == ComparabilityVerdict::NormalizationRequired {
            let Some(s) = normalization else {
                return strict("需要归一化但未提供策略，拒绝出数".into());
            };
            if base_denom <= 0.0 || target_denom <= 0.0 {
                return strict("归一化分母缺失或为零".into());
            }
            (
                Some(s.as_str()),
                Some((
                    s.as_str().to_string(),
                    base_denom,
                    s.denominator_source().to_string(),
                )),
            )
        } else {
            (None, None)
        };

    let mut tree = DiffTree {
        comparability: comparability.clone(),
        normalization: norm_label,
        norm_denom,
        root: DiffNode {
            key: base.key.clone(),
            depth: 0,
            base_total: 0.0,
            target_total: 0.0,
            delta: 0.0,
            delta_pct: None,
            status: DiffStatus::Similar,
            children: Vec::new(),
        },
        nodes: 0,
        added: 0,
        removed: 0,
        refused: Vec::new(),
    };
    let bscale = if tree.normalization.is_some() {
        base_denom
    } else {
        1.0
    };
    let tscale = if tree.normalization.is_some() {
        target_denom
    } else {
        1.0
    };
    let root = walk(Some(base), Some(target), 0, bscale, tscale, &mut tree);
    tree.root = root;
    Ok(tree)
}

fn walk(
    base: Option<&Node>,
    target: Option<&Node>,
    depth: usize,
    bs: f64,
    ts: f64,
    out: &mut DiffTree,
) -> DiffNode {
    let bt = base.map(|n| n.total_w).unwrap_or(0.0);
    let tt = target.map(|n| n.total_w).unwrap_or(0.0);
    let b = bt / bs;
    let t = tt / ts;
    let delta = t - b;
    let delta_pct = if b > 0.0 {
        Some(delta / b * 100.0)
    } else {
        None
    };
    let status = if b <= 0.0 && t > 0.0 {
        out.added += 1;
        DiffStatus::Added
    } else if t <= 0.0 && b > 0.0 {
        out.removed += 1;
        DiffStatus::Removed
    } else if delta_pct.is_none_or(|p| p.abs() < 5.0) {
        DiffStatus::Similar
    } else if delta > 0.0 {
        DiffStatus::Increased
    } else {
        DiffStatus::Decreased
    };
    out.nodes += 1;

    // 路径匹配：两侧子键的并集。同层同名才能对得上——火焰图上的
    // 「同一方法在不同调用路径」是两个不同的差分节点，这是故意的。
    let mut keys: std::collections::BTreeSet<&String> = std::collections::BTreeSet::new();
    for n in base.into_iter().chain(target) {
        keys.extend(n.children.keys());
    }
    let mut children = Vec::new();
    for k in keys {
        let bc = base.and_then(|n| n.children.get(k));
        let tc = target.and_then(|n| n.children.get(k));
        children.push(walk(bc, tc, depth + 1, bs, ts, out));
    }
    DiffNode {
        key: base
            .or(target)
            .map(|n| n.key.clone())
            .unwrap_or_else(|| "<gone>".into()),
        depth,
        base_total: b,
        target_total: t,
        delta,
        delta_pct,
        status,
        children,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aggregate::Aggregation;
    use crate::normalize::NormOptions;
    use poc_05_profile::collapsed::{parse, CollapsedOptions};
    use poc_05_profile::model::{ProfileType::*, WeightSemantics, WeightUnit};

    fn ctx(id: &str) -> ProfileContext {
        ProfileContext {
            id: id.into(),
            profile_type: Some(CpuSampling),
            unit: Some(WeightUnit::Count),
            semantics: Some(WeightSemantics::SampleCount),
            period_ns: Some(10_000_000),
            window_ms: Some(1000),
            cpu_arch: Some("aarch64".into()),
            jdk_version: Some("21".into()),
            collector: Some("async-profiler".into()),
            ..Default::default()
        }
    }

    fn agg(text: &str, pt: ProfileType) -> Aggregation {
        let o = CollapsedOptions {
            profile_type: pt,
            ..Default::default()
        };
        let s = parse(text, "c", &o).samples;
        Aggregation::new("t", &s, pt, NormOptions::default(), None)
    }

    #[test]
    fn identical_contexts_are_comparable() {
        let c = compare(&ctx("b"), &ctx("t"));
        assert_eq!(c.verdict, ComparabilityVerdict::Comparable);
        assert!(c.reasons.is_empty());
        assert!((c.confidence - 1.0).abs() < 1e-9);
    }

    #[test]
    fn cpu_vs_wall_is_not_comparable() {
        // §13.4 第 4 条：CPU 与 wall-clock 必须分开
        let mut t = ctx("t");
        t.profile_type = Some(WallClockSampling);
        t.unit = Some(WeightUnit::Millisecond);
        t.semantics = Some(WeightSemantics::WallTimeEstimate);
        let c = compare(&ctx("b"), &t);
        assert_eq!(c.verdict, ComparabilityVerdict::NotComparable);
        assert!(c.reasons.iter().any(|r| r.dimension == "profile_type"));
        let e = diff_tree(
            &c,
            &agg("r;a 5\n", CpuSampling).root,
            &agg("r;a 9\n", WallClockSampling).root,
            None,
            5.0,
            9.0,
        )
        .expect_err("NOT_COMPARABLE 必须拒出数字");
        assert!(e.contains("NOT_COMPARABLE"), "{e}");
        assert!(!e.contains("delta"), "结论里不该带任何数字：{e}");
    }

    #[test]
    fn different_period_requires_declared_normalization() {
        let mut t = ctx("t");
        t.period_ns = Some(20_000_000);
        let c = compare(&ctx("b"), &t);
        assert_eq!(c.verdict, ComparabilityVerdict::NormalizationRequired);
        assert!(matches!(
            c.suggested_normalization,
            Some(NormalizationStrategy::BySamplingDuration)
        ));
        // 不给策略 ⇒ 拒
        assert!(diff_tree(
            &c,
            &agg("r;a 5\n", CpuSampling).root,
            &agg("r;a 5\n", CpuSampling).root,
            None,
            5.0,
            5.0
        )
        .is_err());
        // 给了策略 ⇒ 出数，且分母来源被写进结果
        let d = diff_tree(
            &c,
            &agg("r;a 5\n", CpuSampling).root,
            &agg("r;a 5\n", CpuSampling).root,
            NormalizationStrategy::BySamplingDuration.into(),
            5.0,
            5.0,
        )
        .expect("声明分母后可比");
        assert!(d.norm_denom.is_some());
        assert_eq!(d.root.status, DiffStatus::Similar);
    }

    #[test]
    fn unknown_axes_lower_confidence_not_verdict() {
        // 硬轴（类型/单位/语义）必须齐备，否则就是 blocker；
        // 软轴缺失只降级到 WARNING 并拉低置信度。
        let t = ProfileContext {
            id: "t".into(),
            profile_type: Some(CpuSampling),
            unit: Some(WeightUnit::Count),
            semantics: Some(WeightSemantics::SampleCount),
            period_ns: Some(10_000_000),
            window_ms: Some(1000),
            ..Default::default()
        };
        let c = compare(&ctx("b"), &t);
        assert_ne!(c.verdict, ComparabilityVerdict::Comparable);
        assert!(
            c.confidence < 1.0,
            "缺证据必须体现在置信度：{}",
            c.confidence
        );
        assert!(c.reasons.iter().all(|r| r.severity != "blocker"));
    }

    #[test]
    fn added_and_removed_are_distinguished_from_increase() {
        let b = agg("r;a 10\nr;b 5\n", CpuSampling);
        let t = agg("r;a 15\nr;c 4\n", CpuSampling);
        let c = compare(&ctx("b"), &ctx("t"));
        let d = diff_tree(&c, &b.root, &t.root, None, b.total_weight, t.total_weight).unwrap();
        // 两份数据的根都是 `r`，所以变化发生在深度 2（all → r → 叶子）
        let r = d.root.children.iter().find(|n| n.key == "r").expect("r");
        let find = |k: &str| r.children.iter().find(|n| n.key == k).unwrap();
        assert_eq!(find("a").status, DiffStatus::Increased);
        assert_eq!(find("b").status, DiffStatus::Removed);
        let cnode = find("c");
        assert_eq!(cnode.status, DiffStatus::Added);
        assert_eq!(cnode.delta_pct, None, "基线为零没有百分比含义");
        assert_eq!((d.added, d.removed), (1, 1));
    }

    #[test]
    fn self_diff_is_exactly_zero() {
        let a = agg("r;x 3\nr;y 4\n", CpuSampling);
        let c = compare(&ctx("b"), &ctx("t"));
        let d = diff_tree(&c, &a.root, &a.root, None, a.total_weight, a.total_weight).unwrap();
        assert_eq!(d.root.delta, 0.0);
        assert!(d.root.children.iter().all(|n| n.delta == 0.0));
        assert!(d
            .root
            .children
            .iter()
            .all(|n| n.status == DiffStatus::Similar));
    }
}
