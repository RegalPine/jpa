//! Span ↔ 线程 / 方法 / Profile / GC / 锁 的证据关联（WP-P6-012，JPA-04-009 §12/§13、
//! JPA-04-007 §13、JPA-02-011 §12.3）。
//!
//! 本模块把 POC-12 的 §15.3 跨域关联表做成产品实现。**输入全部是已落库的 domain
//! 对象**（`Thread` / `LockEvent` / `Sample` / `GcEvent` / `Span`），没有一条路径
//! 去 `use` 兄弟 analysis crate 或 parser crate——共享的是数据，不是 crate 间边
//! （P6 计划 §Stage 5 括号里的原话；架构守护 `architecture_guard` 逐条命中）。
//!
//! # 四分区不是「四档置信度」
//!
//! | 分区 | 成立条件 | 禁止的误判 |
//! |---|---|---|
//! | 已观测 | 数据自己给了身份引用，且能在另一源里核对上 | — |
//! | 已观测但不可核对 | 数据给了名字，快照没抓到 | 改判「线程不存在」 |
//! | 推断 | 只有间接键（tid 反查 / 同线程同时间窗） | 升格成已观测 |
//! | 未关联 | 连间接键都没有 | 被计进推断（§15.5 C1 的反例） |
//!
//! GD-P25 的 C1 按这四列对账：`observed 150`（其中快照未覆盖 59）/ `inferred 6` /
//! `unlinked 0` / `total 156`。把 59 并进「不可关联」或把 24 条空名并进「快照未覆盖」
//! 都会同时错两个数——golden 的 `notes` 针对的正是这一点。
//!
//! # 三条禁令的机器形式
//!
//! 1. **缺身份 ≠ 不存在**：[`may_assert_thread_nonexistence`] 恒 `false`，
//!    [`JvmLinkReport::asserted_absent`] 恒 0（本模块没有任何一处能给「不存在」赋值）。
//! 2. **共现不得被说成原因**：[`CAUSAL_BAN`] 内联禁词 + [`JvmLinkReport::causal_claims`]
//!    恒 0；每条 GC 关联的 `metadata.causal` 都是 `false`——`CorrelationType` 六类
//!    全是时间关联，domain 侧本就没有因果构造入口。
//! 3. **线程 ID 单独不能定身份**：`ThreadReference` 的 `thread_id` 只在
//!    [`ThreadReference::identity_is_stable`] 为真时参与归属；不稳定引用一律跳过并
//!    计入 [`JvmLinkReport::unstable_sample_references`]（JPA-02-003 §8.1「ID 会被复用」）。
//!
//! # 行的量纲
//!
//! `rows` 里每行都是「**一条 Span → 一个目标实体**」的关联，同一 Span 在同一维度
//! 最多一行——这是 C1 的 156 行能逐数核对的前提。事件侧（472 条锁事件、769 条采样）
//! 的计数只进 [`JvmLinkReport`] 的聚合字段，不与 Span 侧的行混排；两种量纲放进同一
//! 张表会让「分区闭合」失去意义。除线程维度外，其余维度只为**已建立的关联**出行，
//! 未建立者以计数形式保留（见 [`JvmLinkReport::links_are_complete_for`]）。
//!
//! 预算沿用 [`crate::critical_path::PathBudget`]（同一份杠杆，不建第二套）：事件 ×
//! Span 的双层循环受 `max_examined_pairs` 约束，越界即停止并输出 [`PartialResult`]。

use std::collections::BTreeMap;

use jpa_domain::gc::GcEvent;
use jpa_domain::ids::RelationId;
use jpa_domain::kernel::{Confidence, ConfidenceLevel, QualityState, SpanId};
use jpa_domain::lock::{LockEvent, LockEventKind, LockEventSource};
use jpa_domain::profile::{Sample, ThreadReference};
use jpa_domain::relation::{
    CorrelationMetadata, CorrelationMethod, CorrelationType, EntityRef, EntityType,
};
use jpa_domain::thread::{PoolReuseConstraint, Thread as ThreadEntity};
use jpa_domain::trace::{CorrelationEvidence, CorrelationStrategy, Span};
use jpa_kernel::{PartialResult, U64Range};

use crate::async_context::{attribute, attribute_any, counter_evidence};
use crate::critical_path::{text_asserts_overlap_is_a_call, PathBudget};
use crate::tree::TraceTree;

/// 无关联行的方法标签（与 POC-12 的 `NO_LINK` 同串，便于逐行对照）。
pub const NO_LINK: &str = "none";
/// 线程名属性的候选键（按序取第一个存在的）。
///
/// 两代写法都得认：`jpa.thread` 是 POC-12 自产导出器用的，`thread.name` 是官方
/// 语义约定名（GD-P20 用的就是这个）。口径跟
/// `tests/fixtures/scripts/otlp-census.py::THREAD_NAME_KEYS` 逐字同串。
pub const THREAD_NAME_KEYS: [&str; 2] = ["jpa.thread", "thread.name"];
/// 线程号属性的候选键，同上（census 侧同名 `THREAD_ID_KEYS`）。
pub const THREAD_ID_KEYS: [&str; 2] = ["jpa.tid", "thread.id"];
/// 名字命中快照。
pub const LABEL_THREAD_NAME: &str = "thread-name";
/// 名字在数据里有、快照没抓到。
pub const LABEL_THREAD_NAME_UNVERIFIED: &str = "thread-name(unverified)";
/// 按线程号属性反查得到的归属。
pub const LABEL_THREAD_ID_INFERRED: &str = "thread-id(inferred)";
/// Span 自报方法。
pub const LABEL_METHOD_ATTRIBUTE: &str = "span-attribute(method)";
/// 采样窗口命中。
pub const LABEL_SAMPLE_WINDOW: &str = "sample-window(inferred)";
/// GC 停顿与 Span 区间共现。
pub const LABEL_GC_COINCIDENCE: &str = "gc-window(coincidence)";
/// 锁的单证据（必须降级）。
pub const LABEL_LOCK_SINGLE: &str = "lock-attribute(single)";
/// 锁的多证据（≥2 条独立证据）。
pub const LABEL_LOCK_MULTI: &str = "lock-multi-evidence";

/// 因果性措辞红线（GC 与重叠共用；「内联禁词」侧）。
pub const CAUSAL_BAN: [&str; 6] = [
    "GC 导致",
    "因为 GC",
    "由 GC 引起",
    "caused by gc",
    "gc caused",
    "gc triggered",
];

/// 文本是否把时间共现说成了原因。
#[must_use]
pub fn text_asserts_caused_by_cooccurrence(text: &str) -> bool {
    let lower = text.to_lowercase();
    CAUSAL_BAN
        .iter()
        .any(|phrase| lower.contains(&phrase.to_lowercase()))
        || text_asserts_overlap_is_a_call(text)
}

/// 能否断言「该线程不存在」。恒 `false`（JPA-04-009 §12.2：抓不到只说明没抓到）。
#[must_use]
pub const fn may_assert_thread_nonexistence() -> bool {
    false
}

/// 关联维度（五维恒在，缺数据也要出数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LinkDimension {
    /// Span ↔ 线程
    Thread,
    /// Span ↔ 方法
    Method,
    /// Span ↔ Profile 采样
    Profile,
    /// Span ↔ GC 停顿
    Gc,
    /// Span ↔ 锁事件
    Lock,
}

impl LinkDimension {
    /// 全部维度。
    pub const ALL: [LinkDimension; 5] = [
        LinkDimension::Thread,
        LinkDimension::Method,
        LinkDimension::Profile,
        LinkDimension::Gc,
        LinkDimension::Lock,
    ];

    /// 报告与 CLI 用的短标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            LinkDimension::Thread => "thread",
            LinkDimension::Method => "method",
            LinkDimension::Profile => "profile",
            LinkDimension::Gc => "gc",
            LinkDimension::Lock => "lock",
        }
    }
}

/// 一个维度上的分区计数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bucket {
    /// 已观测（含「已观测但不可核对」，与 POC-12 的 `thread_linked_observed` 同口径）
    pub observed: usize,
    /// `observed` 的子集：另一源没抓到，无法核对身份
    pub observed_unverified: usize,
    /// 推断（只有间接键）
    pub inferred: usize,
    /// 保持未关联
    pub unlinked: usize,
    /// 身份冲突（两侧证据互斥，两边都不算）
    pub conflicts: usize,
}

impl Bucket {
    /// 可直接核对的已观测数（`observed − observed_unverified`）。
    #[must_use]
    pub fn covered(&self) -> usize {
        self.observed.saturating_sub(self.observed_unverified)
    }

    /// 三桶合计（子集 `observed_unverified` 不重复计入）。
    #[must_use]
    pub fn total(&self) -> usize {
        self.observed + self.inferred + self.unlinked
    }

    /// 子集关系是否成立（`observed_unverified` 绝不能大于 `observed`）。
    #[must_use]
    pub fn subset_is_consistent(&self) -> bool {
        self.observed_unverified <= self.observed
    }

    /// 分区是否闭合于行数：未关联者必须留在表里，不能既被丢出表又被计进推断。
    #[must_use]
    pub fn partition_is_closed(&self, rows: usize) -> bool {
        self.total() == rows && self.subset_is_consistent()
    }
}

/// 锁证据强度分布（JPA-04-009 §13 的多证据口径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LockEvidenceSplit {
    /// ≥2 条独立证据的 Span 数
    pub multi: usize,
    /// 仅 1 条证据、必须降级的 Span 数
    pub single_downgrade: usize,
    /// 声称持锁却零证据的 Span 数
    pub none: usize,
}

impl LockEvidenceSplit {
    /// 参与判定的 Span 总数（三类互斥且全覆盖）。
    #[must_use]
    pub fn total(&self) -> usize {
        self.multi + self.single_downgrade + self.none
    }
}

/// 一条关联行。
#[derive(Debug, Clone)]
pub struct LinkRow {
    /// 维度
    pub dimension: LinkDimension,
    /// Span 的原始 traceId
    pub trace_raw: String,
    /// Span 的原始 spanId
    pub span_raw: String,
    /// 方法标签
    pub label: &'static str,
    /// 是否属于「已观测」侧
    pub observed: bool,
    /// 依据（人读文本，必须非空）
    pub basis: String,
    /// 三元组 + 策略 + 上限 + 分区（domain 类型，唯一的一份）
    pub evidence: CorrelationEvidence,
}

impl LinkRow {
    /// 是否是「保持未关联」行。
    #[must_use]
    pub fn is_unlinked(&self) -> bool {
        self.label == NO_LINK
    }

    /// 是否带齐「方法 + 置信度 + 依据」三元组，且该行的证据本身合格。
    ///
    /// 未关联行不豁免「说明为什么没关联」，也没有目标实体可解——「没有」正是这一行的
    /// 内容；换来的是它必须归到推断侧并留在最低两档，否则一行 `none` 就能携带 HIGH。
    #[must_use]
    pub fn carries_the_triple(&self) -> bool {
        let base = !self.label.is_empty()
            && !self.basis.trim().is_empty()
            && self.evidence.metadata.confidence.value() > 0.0
            && self.evidence.metadata.source_entity.is_resolvable()
            && self.evidence.is_well_formed();
        if self.is_unlinked() {
            base && !self.observed && self.evidence.ceiling <= ConfidenceLevel::Low
        } else {
            base && self.evidence.metadata.target_entity.is_resolvable()
                && self.evidence.metadata.correlation_method != CorrelationMethod::Unknown
        }
    }

    /// 推断行是否带了池复用反证（§7.4 对按线程归属的硬要求）。
    #[must_use]
    pub fn inferred_carries_counter_evidence(&self) -> bool {
        !self.observed || self.evidence.counter_evidence_is_stated()
    }
}

/// 输入。
#[derive(Debug)]
pub struct JvmLinkInput<'a> {
    /// 已解码 Span
    pub spans: &'a [Span],
    /// 已建好的树（只为取原始标识，父链不在本模块重算）
    pub tree: &'a TraceTree,
    /// 线程实体快照（提供「名字 ↔ #N」双向索引）
    pub threads: &'a [ThreadEntity],
    /// 锁事件（三源归一后的 domain 对象，含 ownable 持有）
    pub lock_events: &'a [LockEvent],
    /// Profile 采样
    pub samples: &'a [Sample],
    /// GC 事件
    pub gc_events: &'a [GcEvent],
    /// 跨源时间容差（JFR 与 OTLP 各自取整，POC-12 用同一量）
    pub window_slack_ns: i64,
    /// 遍历预算
    pub budget: &'a PathBudget,
}

/// 跨域关联产出。
#[derive(Debug, Clone)]
pub struct JvmLinkReport {
    /// Span ↔ 线程分区（C1 的对账对象）
    pub thread: Bucket,
    /// Span ↔ 方法分区
    pub method: Bucket,
    /// Span ↔ Profile 分区
    pub profile: Bucket,
    /// Span ↔ GC 分区
    pub gc: Bucket,
    /// Span ↔ 锁分区
    pub lock: Bucket,
    /// 锁证据强度分布
    pub lock_evidence: LockEvidenceSplit,
    /// 逐行证据
    pub rows: Vec<LinkRow>,
    /// `jpa.thread` 属性缺失的 Span 数
    pub name_attr_missing: usize,
    /// `jpa.thread` 为空串的 Span 数（虚拟线程匿名命名，显式缺失）
    pub name_empty: usize,
    /// 名字与 `#N` 互斥的次数
    pub identity_conflicts: usize,
    /// 合法插桩事件数
    pub events_legal: usize,
    /// 事件总数（含不合法者）
    pub events_total: usize,
    /// 带事件的 Span 数
    pub spans_with_events: usize,
    /// 可归属到 Span 的锁事件数（S4 的 115）
    pub lock_events_attributed: usize,
    /// 仅时间重叠、线程不符而被挡下的锁事件数（S4 的 354）
    pub blocked_wrong_thread: usize,
    /// 无法归属到任何 Span 的锁事件数（S4 的 3）
    pub lock_events_unattributed: usize,
    /// 同窗多个同线程 Span（嵌套）的锁事件数——候选数如实报出，不择优
    pub nested_candidates: usize,
    /// 有停顿窗口可核对的 GC 事件数
    pub gc_events_with_window: usize,
    /// 与 Span 区间共现的 (GC 事件, Span) 对数
    pub gc_cooccurrence_pairs: usize,
    /// 与 Span 区间同线程命中的采样数
    pub samples_matched: usize,
    /// 因 `thread_id` 无生命周期而被跳过的采样数
    pub unstable_sample_references: usize,
    /// 被判成「线程不存在」的次数——恒 0
    pub asserted_absent: usize,
    /// 主张因果的关联数——恒 0
    pub causal_claims: usize,
    /// 预算是否合法
    pub budget_is_valid: bool,
    /// 资源与完整性声明
    pub partial: PartialResult,
}

impl JvmLinkReport {
    /// 逐维建立关联并分区。
    #[must_use]
    pub fn build(input: &JvmLinkInput<'_>) -> Self {
        if !input.budget.is_valid() {
            return Self::refused(input);
        }
        let by_name = name_index(input.threads);
        let by_no = number_index(input.threads);
        let name_of = thread_name_index(input.threads);
        let mut rows: Vec<LinkRow> = Vec::new();
        let mut report = Self::skeleton(true);
        let mut examined = 0usize;
        let mut truncated = false;

        // ── 线程维度（C1 的表）─────────────────────────────────────
        for span in input.spans {
            let name = attribute_any(span, &THREAD_NAME_KEYS);
            let tid =
                attribute_any(span, &THREAD_ID_KEYS).and_then(|value| value.parse::<u64>().ok());
            match (name, tid) {
                (Some(thread_name), _) if !thread_name.is_empty() => {
                    let hits = by_name.get(thread_name).cloned().unwrap_or_default();
                    if hits.is_empty() {
                        // 名字在数据里有、快照没抓到：只能判「不可核对」。
                        // 这里**不得**改判「线程不存在」——那是 §12.2 的禁令。
                        report.thread.observed += 1;
                        report.thread.observed_unverified += 1;
                        push(
                            &mut rows,
                            input.tree,
                            span,
                            LABEL_THREAD_NAME_UNVERIFIED,
                            format!("线程名属性 {thread_name}，快照未覆盖，无法核对身份"),
                            EntityType::Thread,
                            thread_name.to_string(),
                        );
                        if let Some(last) = rows.last_mut() {
                            last.evidence
                                .missing_inputs
                                .push("jstack 快照未覆盖该线程名".to_string());
                        }
                    } else if tid.is_some_and(|t| !hits.iter().all(|no| *no == t)) {
                        // 名字与 #N 互斥：两边都不认，谁也不许进分区。
                        report.identity_conflicts += 1;
                        report.thread.conflicts += 1;
                    } else {
                        report.thread.observed += 1;
                        let detail = match tid {
                            Some(t) => format!("线程名 {thread_name} 命中 jstack #{t}"),
                            None => format!("线程名 {thread_name} 命中快照（无 tid 可交叉核对）"),
                        };
                        push(
                            &mut rows,
                            input.tree,
                            span,
                            LABEL_THREAD_NAME,
                            detail,
                            EntityType::Thread,
                            thread_name.to_string(),
                        );
                    }
                }
                (Some(_), _) => {
                    // 属性在、值为空串：虚拟线程匿名命名。显式缺失 ≠ 没记，且
                    // `jstack -l` 根本不列虚拟线程，没有可核对对象 → 不进表。
                    report.name_empty += 1;
                }
                (None, Some(t)) => {
                    report.name_attr_missing += 1;
                    match by_no.get(&t) {
                        Some(names) if !names.is_empty() => {
                            report.thread.inferred += 1;
                            push(
                                &mut rows,
                                input.tree,
                                span,
                                LABEL_THREAD_ID_INFERRED,
                                format!("线程名属性缺失，按 tid={t} 反查得 {}", names[0]),
                                EntityType::Thread,
                                names[0].clone(),
                            );
                            with_counter(&mut rows);
                        }
                        _ => {
                            // 只有 tid、快照里查不到：保持 unlinked，不猜。
                            report.thread.unlinked += 1;
                            push(
                                &mut rows,
                                input.tree,
                                span,
                                NO_LINK,
                                format!("仅 tid={t}，快照里查不到 → 保持 unlinked，不猜"),
                                EntityType::Unknown,
                                format!("tid:{t}"),
                            );
                            with_missing(&mut rows, &["线程名属性", "jstack 快照"]);
                        }
                    }
                }
                (None, None) => {
                    report.name_attr_missing += 1;
                    report.thread.unlinked += 1;
                    push(
                        &mut rows,
                        input.tree,
                        span,
                        NO_LINK,
                        "既无线程名也无 tid，无任何可关联键 → 保持 unlinked".to_string(),
                        EntityType::Unknown,
                        "no-thread-key".to_string(),
                    );
                    with_missing(&mut rows, &["线程名属性", "线程号属性"]);
                }
            }
        }

        // ── 方法维度 ───────────────────────────────────────────────
        for span in input.spans {
            let Some(method) = attribute(span, "jpa.method") else {
                report.method.unlinked += 1;
                continue;
            };
            // 方法名由插桩写进 Span 属性，是数据自报的引用 ⇒ **已观测**。但「栈帧里
            // 确实有这个方法」需要 Stack 表，本轮没有该输入 ⇒ 不做帧匹配、也不声称
            // 做过（见 JvmLinkReport::frame_match_is_attempted）。
            report.method.observed += 1;
            push(
                &mut rows,
                input.tree,
                span,
                LABEL_METHOD_ATTRIBUTE,
                format!("Span 自报方法 {method}（未做栈帧核对：本轮无 Stack 表输入）"),
                EntityType::Method,
                method.to_string(),
            );
            if span.events.is_empty() {
                continue;
            }
            report.spans_with_events += 1;
            let mut previous: Option<i64> = None;
            for event in &span.events {
                report.events_total += 1;
                let at = event.event_timestamp.normalized_nanos();
                let upper = span.end_time.as_ref().and_then(|t| t.normalized_nanos());
                let bad = match (at, span.start_time.normalized_nanos(), upper) {
                    (Some(t), Some(a), Some(b)) => {
                        t < a || t > b || previous.is_some_and(|p| t < p)
                    }
                    (Some(t), _, _) => previous.is_some_and(|p| t < p),
                    (None, _, _) => true,
                };
                if bad {
                    // 事件时间越界只说明「这条事件不能被当作依据」，计数不合并进关联。
                    report.method.conflicts += 1;
                } else {
                    report.events_legal += 1;
                }
                previous = at.or(previous);
            }
        }

        // ── Profile 维度 ───────────────────────────────────────────
        let mut sample_hits: BTreeMap<SpanId, usize> = BTreeMap::new();
        for sample in input.samples {
            let Some(reference) = sample.thread_reference.as_ref() else {
                report.profile.unlinked += 1;
                continue;
            };
            if !reference.identity_is_stable() {
                // 只有可复用 ID、没有生命周期 → 不足以归属（JPA-02-003 §8.1）。
                report.unstable_sample_references += 1;
                report.profile.unlinked += 1;
                continue;
            }
            let Some(at) = sample.sample_timestamp.normalized_nanos() else {
                report.profile.unlinked += 1;
                continue;
            };
            let mut hit: Option<SpanId> = None;
            for span in input.spans {
                if examined >= input.budget.max_examined_pairs {
                    truncated = true;
                    break;
                }
                examined += 1;
                let Some(name) = sample_thread_name(reference) else {
                    continue;
                };
                if attribute_any(span, &THREAD_NAME_KEYS) != Some(name) {
                    continue;
                }
                let (Some(from), Some(to)) = (
                    span.start_time.normalized_nanos(),
                    span.end_time.as_ref().and_then(|t| t.normalized_nanos()),
                ) else {
                    continue;
                };
                if at >= from - input.window_slack_ns && at <= to + input.window_slack_ns {
                    hit = Some(span.span_id);
                    break;
                }
            }
            if truncated {
                break;
            }
            match hit {
                Some(id) => {
                    *sample_hits.entry(id).or_default() += 1;
                    report.samples_matched += 1;
                }
                None => report.profile.unlinked += 1,
            }
        }
        for span in input.spans {
            let Some(hits) = sample_hits.get(&span.span_id) else {
                continue;
            };
            report.profile.inferred += 1;
            push(
                &mut rows,
                input.tree,
                span,
                LABEL_SAMPLE_WINDOW,
                format!("同线程采样 {hits} 条落在该 Span 区间内（采样时刻，非区间端点）"),
                EntityType::Profile,
                format!("execution-sample x {hits}"),
            );
            with_counter(&mut rows);
        }

        // ── GC 维度 ───────────────────────────────────────────────
        let mut gc_hits: BTreeMap<SpanId, usize> = BTreeMap::new();
        for event in input.gc_events {
            let (Some(from), Some(extra)) = (
                event.timestamp.normalized_nanos(),
                event.duration.map(|d| d.as_nanos()),
            ) else {
                report.gc.unlinked += 1;
                continue;
            };
            let to = from.saturating_add(extra);
            report.gc_events_with_window += 1;
            let mut touched = 0usize;
            for span in input.spans {
                if examined >= input.budget.max_examined_pairs {
                    truncated = true;
                    break;
                }
                let (Some(a), Some(b)) = (
                    span.start_time.normalized_nanos(),
                    span.end_time.as_ref().and_then(|t| t.normalized_nanos()),
                ) else {
                    continue;
                };
                examined += 1;
                if a - input.window_slack_ns <= to && b + input.window_slack_ns >= from {
                    touched += 1;
                    *gc_hits.entry(span.span_id).or_default() += 1;
                }
            }
            report.gc_cooccurrence_pairs += touched;
            if truncated {
                break;
            }
        }
        for span in input.spans {
            let Some(hits) = gc_hits.get(&span.span_id) else {
                continue;
            };
            report.gc.inferred += 1;
            push(
                &mut rows,
                input.tree,
                span,
                LABEL_GC_COINCIDENCE,
                format!("与 {hits} 次停顿窗口共现（共现不说明原因）"),
                EntityType::Event,
                format!("gc-pause x {hits}"),
            );
        }

        // ── 锁维度：事件侧归属 + Span 侧证据强度 ───────────────────
        let holdings = ownable_holdings(input.lock_events, &name_of);
        for event in input.lock_events {
            if !is_wait_event(event) {
                continue;
            }
            let Some(start) = event.attempt_at.as_ref().and_then(|t| t.normalized_nanos()) else {
                report.lock_events_unattributed += 1;
                continue;
            };
            let duration =
                i64::try_from(*event.duration_ns.value().unwrap_or(&0)).unwrap_or(i64::MAX);
            let end = start.saturating_add(duration);
            let event_thread = name_of.get(&event.thread_id).map(String::as_str);
            let mut same = 0usize;
            let mut other = 0usize;
            for span in input.spans {
                if examined >= input.budget.max_examined_pairs {
                    truncated = true;
                    break;
                }
                let (Some(a), Some(b)) = (
                    span.start_time.normalized_nanos(),
                    span.end_time.as_ref().and_then(|t| t.normalized_nanos()),
                ) else {
                    continue;
                };
                examined += 1;
                if a.saturating_sub(input.window_slack_ns) > end
                    || b.saturating_add(input.window_slack_ns) < start
                {
                    continue;
                }
                if attribute_any(span, &THREAD_NAME_KEYS) == event_thread {
                    same += 1;
                } else {
                    other += 1;
                }
            }
            if same > 0 {
                report.lock_events_attributed += 1;
                // 同窗多个同线程 Span 是嵌套链。这里刻意不选「最近的一个」，
                // 只把候选数报出来交给报告层（JPA-04-009 §13.4）。
                if same > 1 {
                    report.nested_candidates += same - 1;
                }
            } else if other > 0 {
                // 只有时间重叠、线程对不上：挡下，不归给任何 Span。
                report.blocked_wrong_thread += 1;
            } else {
                report.lock_events_unattributed += 1;
            }
            if truncated {
                break;
            }
        }
        for span in input.spans {
            let Some(evidences) = lock_evidences(input, span, &name_of, &holdings) else {
                continue;
            };
            match evidences.len() {
                0 => {
                    report.lock_evidence.none += 1;
                    report.lock.unlinked += 1;
                }
                1 => {
                    report.lock_evidence.single_downgrade += 1;
                    report.lock.inferred += 1;
                    push(
                        &mut rows,
                        input.tree,
                        span,
                        LABEL_LOCK_SINGLE,
                        format!("单证据（降级）：{}", evidences.join("+")),
                        EntityType::Event,
                        "lock-evidence x 1".to_string(),
                    );
                    with_counter(&mut rows);
                }
                _ => {
                    report.lock_evidence.multi += 1;
                    report.lock.observed += 1;
                    push(
                        &mut rows,
                        input.tree,
                        span,
                        LABEL_LOCK_MULTI,
                        format!("{} 条独立证据：{}", evidences.len(), evidences.join("+")),
                        EntityType::Event,
                        format!("lock-evidence x {}", evidences.len()),
                    );
                }
            }
        }

        report.rows = rows;
        report.partial = if truncated {
            PartialResult::partial(
                vec!["cross-domain-link".to_string()],
                Some(U64Range {
                    start: 0,
                    end: input.spans.len() as u64,
                }),
                vec![format!(
                    "候选对数达到预算上界 {} 后停止，后续事件/采样未比对",
                    input.budget.max_examined_pairs
                )],
            )
        } else {
            PartialResult::complete()
        };
        report
    }

    /// 非法预算的产物：拒绝，并让「拒绝」本身可断言。
    fn refused(input: &JvmLinkInput<'_>) -> Self {
        let mut report = Self::skeleton(false);
        report.name_attr_missing = input
            .spans
            .iter()
            .filter(|span| attribute_any(span, &THREAD_NAME_KEYS).is_none())
            .count();
        report.name_empty = input
            .spans
            .iter()
            .filter(|span| attribute_any(span, &THREAD_NAME_KEYS).is_some_and(str::is_empty))
            .count();
        report.partial =
            PartialResult::empty("遍历预算未设限（上界为 0），跨域关联已拒绝而不是无界运行");
        report
    }

    fn skeleton(budget_is_valid: bool) -> Self {
        Self {
            thread: Bucket::default(),
            method: Bucket::default(),
            profile: Bucket::default(),
            gc: Bucket::default(),
            lock: Bucket::default(),
            lock_evidence: LockEvidenceSplit::default(),
            rows: Vec::new(),
            name_attr_missing: 0,
            name_empty: 0,
            identity_conflicts: 0,
            events_legal: 0,
            events_total: 0,
            spans_with_events: 0,
            lock_events_attributed: 0,
            blocked_wrong_thread: 0,
            lock_events_unattributed: 0,
            nested_candidates: 0,
            gc_events_with_window: 0,
            gc_cooccurrence_pairs: 0,
            samples_matched: 0,
            unstable_sample_references: 0,
            asserted_absent: 0,
            causal_claims: 0,
            budget_is_valid,
            partial: PartialResult::complete(),
        }
    }

    /// §15.5 C1：线程三分区互斥且覆盖全表，每行带三元组，观测与推断同时非空。
    #[must_use]
    pub fn passes_c1(&self) -> bool {
        self.thread
            .partition_is_closed(self.rows_of(LinkDimension::Thread))
            && self.rows.iter().all(LinkRow::carries_the_triple)
            && self.thread.observed > 0
            && self.thread.inferred > 0
            && self.thread.conflicts == self.identity_conflicts
    }

    /// 某维度的行数。
    #[must_use]
    pub fn rows_of(&self, dimension: LinkDimension) -> usize {
        self.rows
            .iter()
            .filter(|row| row.dimension == dimension)
            .count()
    }

    /// 该维度的行与分区是否同量纲闭合。
    ///
    /// 线程维度要求「含未关联行」也闭合（C1 的 156 行）；其余维度只为已建立的关联
    /// 出行，未建立者只留计数，因此判据是「观测 + 推断 == 行数」。
    #[must_use]
    pub fn links_are_complete_for(&self, dimension: LinkDimension) -> bool {
        let rows = self.rows_of(dimension);
        let bucket = self.bucket_of(dimension);
        if dimension == LinkDimension::Thread {
            bucket.partition_is_closed(rows)
        } else {
            bucket.observed + bucket.inferred == rows && bucket.subset_is_consistent()
        }
    }

    /// 五个维度是否都有结论（哪怕是全 0，也要能被区分「算了且为 0」与「没算」）。
    #[must_use]
    pub fn every_dimension_is_reported(&self) -> bool {
        LinkDimension::ALL
            .iter()
            .all(|dimension| self.links_are_complete_for(*dimension))
    }

    /// 取某维度的分区计数。
    #[must_use]
    pub fn bucket_of(&self, dimension: LinkDimension) -> &Bucket {
        match dimension {
            LinkDimension::Thread => &self.thread,
            LinkDimension::Method => &self.method,
            LinkDimension::Profile => &self.profile,
            LinkDimension::Gc => &self.gc,
            LinkDimension::Lock => &self.lock,
        }
    }

    /// 线程维度的未关联行是否真的留在了表里（被丢掉是本模块最常见的作弊形态）。
    #[must_use]
    pub fn unlinked_is_retained(&self) -> bool {
        self.rows.iter().filter(|row| row.is_unlinked()).count() == self.thread.unlinked
    }

    /// 「缺身份不等于不存在」是否成立：恒 0 计数 + 恒假判定同时成立。
    #[must_use]
    pub fn absence_is_not_nonexistence(&self) -> bool {
        self.asserted_absent == 0 && !may_assert_thread_nonexistence()
    }

    /// 没有任何一行主张因果，也没有任何一行的类型落进「未知关联类型」。
    #[must_use]
    pub fn no_causal_claim(&self) -> bool {
        self.causal_claims == 0
            && self.rows.iter().all(|row| !row.evidence.metadata.causal)
            && self.rows.iter().all(|row| {
                row.is_unlinked() || row.evidence.metadata.relation_type != CorrelationType::Unknown
            })
    }

    /// 帧匹配是否被声称做过。恒 `false`——本轮没有 Stack 表输入。
    #[must_use]
    pub fn frame_match_is_attempted() -> bool {
        false
    }

    /// 推断行是否都带了池复用反证。
    #[must_use]
    pub fn inferred_rows_carry_counter_evidence(&self) -> bool {
        self.rows
            .iter()
            .all(LinkRow::inferred_carries_counter_evidence)
    }

    /// 单证据锁关联是否被降级到 MEDIUM 以下（§13.2 的降级要求）。
    #[must_use]
    pub fn single_evidence_is_capped(&self) -> bool {
        self.rows.iter().all(|row| {
            row.label != LABEL_LOCK_SINGLE || row.evidence.ceiling <= PoolReuseConstraint::CEILING
        })
    }

    /// 本模块产出的全部说明文本（供禁词自检）。
    #[must_use]
    pub fn summary_lines(&self) -> Vec<String> {
        let mut lines = vec![
            format!(
                "线程分区：观测 {}（其中快照未覆盖 {}）/ 推断 {} / 未关联 {} / 冲突 {}",
                self.thread.observed,
                self.thread.observed_unverified,
                self.thread.inferred,
                self.thread.unlinked,
                self.thread.conflicts
            ),
            format!(
                "方法 {} / Profile {} / GC {} / 锁 {}；锁证据 多 {} 单 {} 零 {}",
                self.method.total(),
                self.profile.total(),
                self.gc.total(),
                self.lock.total(),
                self.lock_evidence.multi,
                self.lock_evidence.single_downgrade,
                self.lock_evidence.none
            ),
            format!(
                "锁事件：归属 {} / 仅重叠线程不符挡下 {} / 无法归属 {}；同窗嵌套候选 {}",
                self.lock_events_attributed,
                self.blocked_wrong_thread,
                self.lock_events_unattributed,
                self.nested_candidates
            ),
            format!(
                "GC 有窗口事件 {} 条，共现 {} 对；采样同线程命中 {} 条，ID 无生命周期跳过 {} 条",
                self.gc_events_with_window,
                self.gc_cooccurrence_pairs,
                self.samples_matched,
                self.unstable_sample_references
            ),
        ];
        lines.extend(self.rows.iter().map(|row| row.basis.clone()));
        lines.extend(self.partial.reasons.iter().cloned());
        lines
    }

    /// 说明文本是否干净（既不含因果措辞，也不含「重叠即调用」的措辞）。
    #[must_use]
    pub fn text_is_clean(&self) -> bool {
        self.summary_lines()
            .iter()
            .all(|line| !text_asserts_caused_by_cooccurrence(line))
    }
}

/// 一个方法标签的档案。
///
/// 集中成一个 `match` 而不是散落在各处：审计「哪条标签允许 HIGH」只需要读这里。
/// 做成结构体而不是元组是为了可读性——五个同类型字段排在一起很容易记错顺序。
#[derive(Debug, Clone, Copy)]
struct RowProfile {
    /// 所属维度
    dimension: LinkDimension,
    /// §14.1 策略
    strategy: CorrelationStrategy,
    /// 三元组里的判定方法
    method: CorrelationMethod,
    /// 本行适用的置信档（同时作为 `MultiEvidence` 的最强独立证据）
    ceiling: ConfidenceLevel,
    /// 是否归入「已观测」侧
    observed: bool,
}

const fn row_profile(
    dimension: LinkDimension,
    strategy: CorrelationStrategy,
    method: CorrelationMethod,
    ceiling: ConfidenceLevel,
    observed: bool,
) -> RowProfile {
    RowProfile {
        dimension,
        strategy,
        method,
        ceiling,
        observed,
    }
}

fn profile_of(label: &'static str) -> RowProfile {
    match label {
        LABEL_THREAD_NAME => row_profile(
            LinkDimension::Thread,
            CorrelationStrategy::ThreadInterval,
            CorrelationMethod::ThreadContext,
            ConfidenceLevel::Medium,
            true,
        ),
        LABEL_THREAD_NAME_UNVERIFIED => row_profile(
            LinkDimension::Thread,
            CorrelationStrategy::Degraded,
            CorrelationMethod::ThreadContext,
            ConfidenceLevel::Low,
            true,
        ),
        LABEL_THREAD_ID_INFERRED => row_profile(
            LinkDimension::Thread,
            CorrelationStrategy::ThreadInterval,
            CorrelationMethod::IdentityKey,
            PoolReuseConstraint::CEILING,
            false,
        ),
        LABEL_METHOD_ATTRIBUTE => row_profile(
            LinkDimension::Method,
            CorrelationStrategy::ExplicitContext,
            CorrelationMethod::ObjectReference,
            ConfidenceLevel::High,
            true,
        ),
        // 采样窗口只能到 LOW：`TIME_WINDOW` 单独成立时不得给出更高上限
        // （JPA-04-009 §14.1 末句），否则「同线程同窗」就能冒充身份核对。
        LABEL_SAMPLE_WINDOW => row_profile(
            LinkDimension::Profile,
            CorrelationStrategy::TimeWindow,
            CorrelationMethod::IntervalOverlap,
            ConfidenceLevel::Low,
            false,
        ),
        LABEL_GC_COINCIDENCE => row_profile(
            LinkDimension::Gc,
            CorrelationStrategy::TimeWindow,
            CorrelationMethod::StatisticalCooccurrence,
            ConfidenceLevel::Low,
            false,
        ),
        LABEL_LOCK_SINGLE => row_profile(
            LinkDimension::Lock,
            CorrelationStrategy::ThreadPoolInferred,
            CorrelationMethod::IntervalOverlap,
            PoolReuseConstraint::CEILING,
            false,
        ),
        LABEL_LOCK_MULTI => row_profile(
            LinkDimension::Lock,
            CorrelationStrategy::MultiEvidence,
            CorrelationMethod::IntervalOverlap,
            ConfidenceLevel::Medium,
            true,
        ),
        NO_LINK => row_profile(
            LinkDimension::Thread,
            CorrelationStrategy::Degraded,
            CorrelationMethod::Unknown,
            ConfidenceLevel::VeryLow,
            false,
        ),
        // 新加标签却忘了在这里登记：落到最保守档，并且由行数断言在测试里翻红。
        _ => row_profile(
            LinkDimension::Thread,
            CorrelationStrategy::Degraded,
            CorrelationMethod::Unknown,
            ConfidenceLevel::VeryLow,
            false,
        ),
    }
}

/// 该置信档的代表值（取区间中点）。
///
/// 不用下界是有意的：`VeryLow` 的下界是 `0.0`，会让「这条关联有没有置信度」与
/// 「它的置信度极低」在数值上无法区分，也会让 [`LinkRow::carries_the_triple`]
/// 的存在性检查变成恒假。
fn confidence_for(level: ConfidenceLevel) -> f32 {
    match level {
        ConfidenceLevel::VeryLow => 0.1,
        ConfidenceLevel::Low => 0.3,
        ConfidenceLevel::Medium => 0.6,
        ConfidenceLevel::High => 0.8,
        ConfidenceLevel::VeryHigh => 0.95,
    }
}

/// 追加一行。
fn push(
    rows: &mut Vec<LinkRow>,
    tree: &TraceTree,
    span: &Span,
    label: &'static str,
    basis: String,
    target_kind: EntityType,
    target_id: String,
) {
    let profile = profile_of(label);
    let (trace_raw, span_raw) = tree
        .raw_key(span.span_id)
        .cloned()
        .unwrap_or((String::new(), span.span_id.to_string()));
    let source = EntityRef::new(EntityType::Span, format!("{trace_raw}/{span_raw}"))
        .expect("内部拼接的实体标识不为空");
    let sink = EntityRef::new(target_kind, target_id).expect("内部拼接的实体标识不为空");
    let metadata = CorrelationMetadata::new(
        RelationId::new(),
        source,
        sink,
        relation_type_for(profile.dimension, profile.observed),
        profile.method,
        Confidence::new(confidence_for(profile.ceiling)).expect("档位代表值恒在 [0,1]"),
    );
    let origin = if profile.observed {
        QualityState::Observed
    } else {
        QualityState::Inferred
    };
    // `MultiEvidence` 没有固定上限，第四参必须给；其余策略忽略它。留 `None` 会被
    // domain 保守压到 LOW，那一行就再也过不了 `within_ceiling()`。
    let evidence =
        CorrelationEvidence::new(metadata, profile.strategy, origin, Some(profile.ceiling));
    rows.push(LinkRow {
        dimension: profile.dimension,
        trace_raw,
        span_raw,
        label,
        observed: profile.observed,
        basis,
        evidence,
    });
}

/// 给刚追加的推断行随附池复用反证。
fn with_counter(rows: &mut [LinkRow]) {
    if let Some(last) = rows.last_mut() {
        last.evidence.counter_evidence = Some(counter_evidence().to_string());
    }
}

/// 给刚追加的降级行随附缺失项清单（§14.1 要求 `DEGRADED` 必带）。
fn with_missing(rows: &mut [LinkRow], missing: &[&str]) {
    if let Some(last) = rows.last_mut() {
        last.evidence
            .missing_inputs
            .extend(missing.iter().map(|item| (*item).to_string()));
    }
}

/// 关联类型：观测侧是序列关联，推断侧是窗口/共现关联——**六类里没有因果**，
/// 这正是 `causal` 无法被顺手置真的原因。
fn relation_type_for(dimension: LinkDimension, observed: bool) -> CorrelationType {
    match (dimension, observed) {
        (_, true) => CorrelationType::SequenceAssociation,
        (LinkDimension::Gc, false) => CorrelationType::TemporalCoincidence,
        (LinkDimension::Profile, false) | (LinkDimension::Lock, false) => {
            CorrelationType::WindowAssociation
        }
        (LinkDimension::Thread, false) | (LinkDimension::Method, false) => {
            CorrelationType::TemporalPrecedence
        }
    }
}

/// 名字 → 该名字对应的 `#N` 集合（同名多号即冲突，必须全部留下才可判）。
fn name_index(threads: &[ThreadEntity]) -> BTreeMap<String, Vec<u64>> {
    let mut index: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for entity in threads {
        let Some(name) = entity.thread_name.as_deref() else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        index
            .entry(name.to_string())
            .or_default()
            .push(entity.identity.jvm_thread_id);
    }
    index
}

/// `#N` → 名字列表（反查通道；同号多名说明该号不足以定身份）。
fn number_index(threads: &[ThreadEntity]) -> BTreeMap<u64, Vec<String>> {
    let mut index: BTreeMap<u64, Vec<String>> = BTreeMap::new();
    for entity in threads {
        let Some(name) = entity.thread_name.as_deref() else {
            continue;
        };
        index
            .entry(entity.identity.jvm_thread_id)
            .or_default()
            .push(name.to_string());
    }
    index
}

/// 线程实体 id → 名字（锁事件的 `thread_id` 只能经此回到名字）。
fn thread_name_index(threads: &[ThreadEntity]) -> BTreeMap<jpa_domain::ids::ThreadId, String> {
    threads
        .iter()
        .filter_map(|entity| {
            entity
                .thread_name
                .as_deref()
                .map(|name| (entity.id, name.to_string()))
        })
        .collect()
}

/// 参与时间窗归属的三类等待事件（`MonitorHold` / ownable 持有是**状态**，不参与）。
fn is_wait_event(event: &LockEvent) -> bool {
    matches!(
        event.kind,
        LockEventKind::MonitorEnterAttempt
            | LockEventKind::MonitorWait
            | LockEventKind::ThreadPark
            | LockEventKind::MonitorAwait
            | LockEventKind::AqsConditionWait
    )
}

/// 从 ownable 持有记录导出「线程名 → 持有条数」。
fn ownable_holdings(
    events: &[LockEvent],
    name_of: &BTreeMap<jpa_domain::ids::ThreadId, String>,
) -> BTreeMap<String, usize> {
    let mut holdings: BTreeMap<String, usize> = BTreeMap::new();
    for event in events {
        if event.kind != LockEventKind::OwnableSynchronizerHold
            && event.source != LockEventSource::OwnableSynchronizers
        {
            continue;
        }
        let Some(name) = name_of.get(&event.thread_id) else {
            continue;
        };
        *holdings.entry(name.clone()).or_default() += 1;
    }
    holdings
}

/// 一条 Span 的锁证据清单。`None` 表示该 Span 根本没声称与锁有关（不参与统计）。
///
/// 三面证据与 POC-12 的 S5 逐字对应；两把锁的标识在不同源里不可直接相等
/// （OTLP 给 identityHashCode、JFR/jstack 给对象地址），因此对齐**只按同线程 +
/// 同时间窗**，地址不同不算冲突。
fn lock_evidences(
    input: &JvmLinkInput<'_>,
    span: &Span,
    name_of: &BTreeMap<jpa_domain::ids::ThreadId, String>,
    holdings: &BTreeMap<String, usize>,
) -> Option<Vec<&'static str>> {
    let claims = attribute(span, "jpa.lock.monitor").is_some()
        || attribute(span, "jpa.lock.aqs").is_some()
        || attribute(span, "jpa.lock.holds").is_some();
    if !claims {
        return None;
    }
    let mut evidences = vec!["OTLP 锁属性"];
    let thread = attribute_any(span, &THREAD_NAME_KEYS);
    let (Some(from), Some(to)) = (
        span.start_time.normalized_nanos(),
        span.end_time.as_ref().and_then(|t| t.normalized_nanos()),
    ) else {
        return Some(evidences);
    };
    let in_jfr = input.lock_events.iter().any(|event| {
        is_wait_event(event)
            && name_of.get(&event.thread_id).map(String::as_str) == thread
            && event
                .attempt_at
                .as_ref()
                .and_then(|t| t.normalized_nanos())
                .is_some_and(|at| {
                    at + input.window_slack_ns >= from && at <= to + input.window_slack_ns
                })
    });
    if in_jfr {
        evidences.push("JFR 同线程锁事件");
    }
    let in_dump = thread.is_some_and(|name| holdings.get(name).copied().unwrap_or(0) > 0);
    if in_dump {
        evidences.push("jstack -l ownable 持有");
    }
    Some(evidences)
}

/// 采样线程名的快捷取法（`ThreadReference` 的名字只做展示，不做身份）。
fn sample_thread_name(reference: &ThreadReference) -> Option<&str> {
    reference.thread_name.as_deref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::gc::GcEventType;
    use jpa_domain::ids::{RecordingId, SampleId};
    use jpa_domain::kernel::{DataSourceId, EventId, JvmInstanceId, TraceId};
    use jpa_domain::profile::{SampleWeight, WeightSemantics, WeightUnit};
    use jpa_domain::quality::Presence;
    use jpa_domain::thread::ThreadId as LogicalThreadId;
    use jpa_domain::thread::ThreadType;
    use jpa_domain::trace::{ParentRelation, SpanIdentity, SpanKind};
    use jpa_kernel::{ClockDomainId, Duration, RawUnit, ResultCompliance, TimeScale, Timestamp};

    fn ns(value: i64) -> Timestamp {
        Timestamp::from_raw(
            value,
            RawUnit::Nanosecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    fn span_with(trace_raw: &str, span_raw: &str, attrs: &[(&str, &str)]) -> Span {
        let mut span = Span::new(SpanId::new(), TraceId::new(), ns(0), SpanKind::Internal);
        span.identity = SpanIdentity::new(trace_raw, span_raw, span.span_id);
        span.parent = ParentRelation::root();
        span.span_attributes = attrs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        span
    }

    /// 带起止时间的 Span（跨域归属只处理时间齐全者，缺端点者另行披露）。
    fn timed(trace_raw: &str, span_raw: &str, attrs: &[(&str, &str)], from: i64, to: i64) -> Span {
        let mut span = span_with(trace_raw, span_raw, attrs);
        span.start_time = ns(from);
        span.end_time = Some(ns(to));
        span
    }

    /// 一个线程快照条目，同时返回实体 id 供锁事件引用。
    fn named_thread(name: &str, no: u64) -> ThreadEntity {
        let identity = LogicalThreadId {
            jvm_instance_id: JvmInstanceId::new(),
            jvm_thread_id: no,
            thread_type: ThreadType::Platform,
            native_thread_id: None,
        };
        let mut entity = ThreadEntity::new(jpa_domain::ids::ThreadId::new(), identity);
        entity.thread_name = Some(name.to_string());
        entity
    }

    fn event_for(
        thread: &ThreadEntity,
        at: i64,
        duration: u64,
        kind: LockEventKind,
        source: LockEventSource,
    ) -> LockEvent {
        let mut event = LockEvent::new(
            format!("ev-{kind:?}-{at}"),
            jpa_domain::ids::LockId::new(),
            thread.id,
            kind,
            source,
            Confidence::CERTAIN,
        );
        event.attempt_at = Some(ns(at));
        event.duration_ns = Presence::measured(duration);
        event.locator = Some(format!("fixture:{at}"));
        event
    }

    fn park(thread: &ThreadEntity, at: i64, duration: u64) -> LockEvent {
        event_for(
            thread,
            at,
            duration,
            LockEventKind::ThreadPark,
            LockEventSource::Jfr,
        )
    }

    fn ownable(thread: &ThreadEntity, at: i64) -> LockEvent {
        event_for(
            thread,
            at,
            0,
            LockEventKind::OwnableSynchronizerHold,
            LockEventSource::OwnableSynchronizers,
        )
    }

    fn sample_by_name(name: &str, at: i64) -> Sample {
        let mut sample = Sample::new(
            SampleId::new(),
            RecordingId::new(),
            ns(at),
            SampleWeight::raw(1.0, WeightUnit::Count, WeightSemantics::SampleCount),
            "jdk.ExecutionSample",
        )
        .expect("事件类型非空");
        sample.thread_reference = Some(thread_reference(Some(name.to_string()), None, None));
        sample
    }

    fn thread_reference(
        name: Option<String>,
        id: Option<u64>,
        lifecycle: Option<String>,
    ) -> ThreadReference {
        ThreadReference {
            jvm_thread_identity: None,
            os_thread_identity: None,
            thread_name: name,
            thread_id: id,
            thread_lifecycle: lifecycle,
            thread_type: Some(ThreadType::Platform),
        }
    }

    fn gc_pause(at: i64, width: i64) -> GcEvent {
        let jvm = JvmInstanceId::new();
        let mut event = GcEvent::new(
            EventId::new(),
            jvm,
            DataSourceId::new(),
            GcEventType::Pause,
            ns(at),
        );
        event.duration = Some(Duration::from_nanos(width));
        event
    }

    fn row<'a>(rows: &'a [LinkRow], label: &str) -> Option<&'a LinkRow> {
        rows.iter().find(|row| row.label == label)
    }

    fn build(
        spans: &[Span],
        threads: &[ThreadEntity],
        lock_events: &[LockEvent],
        samples: &[Sample],
        gc_events: &[GcEvent],
        budget: &PathBudget,
    ) -> JvmLinkReport {
        let tree = TraceTree::build(&crate::tree::TreeInput::new(spans));
        JvmLinkReport::build(&JvmLinkInput {
            spans,
            tree: &tree,
            threads,
            lock_events,
            samples,
            gc_events,
            window_slack_ns: 0,
            budget,
        })
    }

    /// 四种线程归属形态一次跑齐：命中快照 / 快照未覆盖 / tid 反查 / 无键。
    fn four_way() -> JvmLinkReport {
        let worker = named_thread("worker-0", 10);
        let caller = named_thread("caller-0", 11);
        let spans = vec![
            timed(
                "t1",
                "a1",
                &[("jpa.thread", "worker-0"), ("jpa.tid", "10")],
                0,
                100,
            ),
            timed("t1", "a2", &[("jpa.thread", "ghost-9")], 0, 100),
            timed("t1", "a3", &[("jpa.tid", "11")], 0, 100),
            timed("t1", "a4", &[("jpa.tid", "99")], 0, 100),
        ];
        build(
            &spans,
            &[worker, caller],
            &[],
            &[],
            &[],
            &PathBudget::CONSERVATIVE,
        )
    }

    #[test]
    fn the_four_partitions_are_kept_apart() {
        let report = four_way();
        assert_eq!(report.thread.observed, 2, "命中与未覆盖都是观测侧");
        assert_eq!(report.thread.observed_unverified, 1, "其中快照未覆盖 1 条");
        assert_eq!(report.thread.covered(), 1);
        assert_eq!(report.thread.inferred, 1, "tid 反查只算推断");
        assert_eq!(report.thread.unlinked, 1, "连 tid 都查不到才算未关联");
        assert_eq!(report.thread.conflicts, 0);
        assert!(report.passes_c1());
        assert!(report.unlinked_is_retained());
        assert_eq!(report.rows_of(LinkDimension::Thread), 4);
    }

    #[test]
    fn an_uncovered_name_is_not_read_as_thread_nonexistence() {
        let report = four_way();
        let ghost = row(&report.rows, LABEL_THREAD_NAME_UNVERIFIED).expect("未覆盖行必须留表");
        assert!(ghost.basis.contains("快照未覆盖"));
        assert!(!ghost.basis.contains("不存在"), "抓不到 ≠ 不存在");
        assert!(ghost.evidence.missing_inputs_are_labelled());
        assert_eq!(ghost.evidence.ceiling, ConfidenceLevel::Low);
        assert!(report.absence_is_not_nonexistence());
        assert_eq!(report.asserted_absent, 0);
    }

    #[test]
    fn an_identity_conflict_enters_no_partition() {
        let worker = named_thread("worker-0", 10);
        let spans = vec![timed(
            "t1",
            "a1",
            &[("jpa.thread", "worker-0"), ("jpa.tid", "12")],
            0,
            100,
        )];
        let report = build(&spans, &[worker], &[], &[], &[], &PathBudget::CONSERVATIVE);
        assert_eq!(report.thread.conflicts, 1);
        assert_eq!(report.identity_conflicts, 1);
        assert_eq!(report.thread.total(), 0, "互斥证据两边都不算");
        assert_eq!(report.rows_of(LinkDimension::Thread), 0);
    }

    #[test]
    fn an_empty_name_is_not_merged_with_an_uncovered_one() {
        // GD-P25 的 notes 针对的就是这一点：空名 24 与快照未覆盖 59 不得合并成一个数。
        let worker = named_thread("worker-0", 10);
        let spans = vec![
            timed("t1", "a1", &[("jpa.thread", "")], 0, 100),
            timed("t1", "a2", &[("jpa.thread", "ghost-9")], 0, 100),
        ];
        let report = build(&spans, &[worker], &[], &[], &[], &PathBudget::CONSERVATIVE);
        assert_eq!(report.name_empty, 1);
        assert_eq!(report.name_attr_missing, 0);
        assert_eq!(report.thread.observed_unverified, 1);
        assert_eq!(report.rows_of(LinkDimension::Thread), 1, "空名不进表");
        assert!(report.thread.partition_is_closed(1));
    }

    #[test]
    fn a_tid_reverse_lookup_stops_at_the_reuse_ceiling() {
        let caller = named_thread("caller-0", 11);
        let spans = vec![timed("t1", "a3", &[("jpa.tid", "11")], 0, 100)];
        let report = build(&spans, &[caller], &[], &[], &[], &PathBudget::CONSERVATIVE);
        let inferred = row(&report.rows, LABEL_THREAD_ID_INFERRED).expect("推断行必须在表");
        assert!(!inferred.observed);
        assert_eq!(inferred.evidence.ceiling, PoolReuseConstraint::CEILING);
        assert!(inferred.evidence.metadata.confidence.level() <= PoolReuseConstraint::CEILING);
        assert!(report.inferred_rows_carry_counter_evidence());
        assert!(inferred
            .evidence
            .counter_evidence
            .as_deref()
            .is_some_and(|text| text.contains("复用")));
    }

    #[test]
    fn a_lock_event_on_another_thread_is_blocked_not_borrowed() {
        let worker = named_thread("worker-0", 10);
        let other = named_thread("other-0", 20);
        let spans = vec![timed("t1", "a1", &[("jpa.thread", "worker-0")], 0, 100)];
        let events = vec![park(&other, 10, 20)];
        let report = build(
            &spans,
            &[worker, other],
            &events,
            &[],
            &[],
            &PathBudget::CONSERVATIVE,
        );
        assert_eq!(report.blocked_wrong_thread, 1, "只有时间重叠不算归属");
        assert_eq!(report.lock_events_attributed, 0);
        assert_eq!(report.rows_of(LinkDimension::Lock), 0);
        assert!(report.links_are_complete_for(LinkDimension::Lock));
        assert!(report.every_dimension_is_reported());
    }

    #[test]
    fn a_single_lock_evidence_is_downgraded_and_disputed() {
        let worker = named_thread("http-worker-0", 40);
        let spans = vec![timed(
            "t1",
            "s1",
            &[("jpa.thread", "http-worker-0"), ("jpa.lock.monitor", "0x1")],
            0,
            100,
        )];
        let report = build(&spans, &[worker], &[], &[], &[], &PathBudget::CONSERVATIVE);
        assert_eq!(report.lock_evidence.single_downgrade, 1);
        assert_eq!(report.lock_evidence.multi, 0);
        let single = row(&report.rows, LABEL_LOCK_SINGLE).expect("单证据行必须留表");
        assert!(!single.observed, "单证据不得进已观测侧");
        assert!(single.evidence.strategy.requires_counter_evidence());
        assert!(single.evidence.counter_evidence_is_stated());
        assert!(report.single_evidence_is_capped());
    }

    #[test]
    fn three_independent_proofs_raise_a_multi_evidence_row() {
        let holder = named_thread("aqs-holder-0", 31);
        let spans = vec![timed(
            "t1",
            "m1",
            &[("jpa.thread", "aqs-holder-0"), ("jpa.lock.aqs", "0x2")],
            0,
            100,
        )];
        let events = vec![park(&holder, 20, 10), ownable(&holder, 30)];
        let report = build(
            &spans,
            &[holder],
            &events,
            &[],
            &[],
            &PathBudget::CONSERVATIVE,
        );
        assert_eq!(report.lock_evidence.multi, 1);
        let multi = row(&report.rows, LABEL_LOCK_MULTI).expect("多证据行必须留表");
        assert!(multi.basis.contains("3 条独立证据"));
        // MultiEvidence 没有固定上限，第四参没给就会被压到 LOW——这里必须是真的 MEDIUM。
        assert_eq!(multi.evidence.ceiling, ConfidenceLevel::Medium);
        assert!(multi.evidence.within_ceiling());
        assert!(multi.evidence.is_well_formed());
        assert_eq!(report.lock_events_attributed, 1);
    }

    #[test]
    fn gc_coincidence_is_reported_as_coincidence() {
        let worker = named_thread("worker-0", 10);
        let spans = vec![timed("t1", "a1", &[("jpa.thread", "worker-0")], 0, 100)];
        let events = vec![gc_pause(40, 10)];
        let report = build(
            &spans,
            &[worker],
            &[],
            &[],
            &events,
            &PathBudget::CONSERVATIVE,
        );
        assert_eq!(report.gc.inferred, 1);
        assert_eq!(report.gc_cooccurrence_pairs, 1);
        let gc = row(&report.rows, LABEL_GC_COINCIDENCE).expect("GC 关联行必须留表");
        assert!(!gc.evidence.metadata.causal, "六类关联类型里没有因果入口");
        assert_eq!(
            gc.evidence.metadata.relation_type,
            CorrelationType::TemporalCoincidence
        );
        assert!(gc.basis.contains("共现不说明原因"));
        assert!(report.no_causal_claim());
        assert!(report.text_is_clean());
    }

    #[test]
    fn the_causal_ban_is_not_vacuous() {
        // 正控：把禁词真写进去必须翻红，否则“全部通过”什么也没证明。
        assert!(text_asserts_caused_by_cooccurrence("GC 导致该 Span 变慢"));
        assert!(text_asserts_caused_by_cooccurrence("caused by GC"));
        assert!(text_asserts_caused_by_cooccurrence("两条 Span 重叠即调用"));
        assert!(!text_asserts_caused_by_cooccurrence(
            "与 1 次停顿窗口共现（共现不说明原因）"
        ));
        assert_eq!(CAUSAL_BAN.len(), 6);
        assert!(!may_assert_thread_nonexistence());
    }

    #[test]
    fn a_reused_thread_id_without_lifecycle_cannot_borrow_an_identity() {
        let worker = named_thread("worker-0", 10);
        let spans = vec![timed("t1", "a1", &[("jpa.thread", "worker-0")], 0, 100)];
        let mut unstable = Sample::new(
            SampleId::new(),
            RecordingId::new(),
            ns(50),
            SampleWeight::raw(1.0, WeightUnit::Count, WeightSemantics::SampleCount),
            "jdk.ExecutionSample",
        )
        .expect("事件类型非空");
        // 只有可复用 ID、没有生命周期 → 不足以归属（JPA-02-003 §8.1）。
        unstable.thread_reference = Some(thread_reference(
            Some("worker-0".to_string()),
            Some(7),
            None,
        ));
        let stable = sample_by_name("worker-0", 60);
        let report = build(
            &spans,
            &[worker],
            &[],
            &[unstable, stable],
            &[],
            &PathBudget::CONSERVATIVE,
        );
        assert_eq!(report.unstable_sample_references, 1);
        assert_eq!(report.samples_matched, 1, "合格引用仍可命中");
        let profile = row(&report.rows, LABEL_SAMPLE_WINDOW).expect("采样行必须留表");
        assert_eq!(profile.evidence.ceiling, ConfidenceLevel::Low);
        assert!(profile.evidence.counter_evidence_is_stated());
        assert!(report.links_are_complete_for(LinkDimension::Profile));
    }

    #[test]
    fn an_unset_budget_refuses_the_linking() {
        let report = four_way();
        assert!(report.budget_is_valid);
        let spans: Vec<Span> = Vec::new();
        let refused = build(
            &spans,
            &[],
            &[],
            &[],
            &[],
            &PathBudget {
                max_path_nodes: 0,
                ..PathBudget::CONSERVATIVE
            },
        );
        assert!(!refused.budget_is_valid);
        assert!(refused.rows.is_empty());
        assert_eq!(refused.partial.completeness, ResultCompliance::Empty);
        assert!(!refused.partial.usable);
        assert!(refused
            .partial
            .reasons
            .iter()
            .any(|reason| reason.contains("拒绝")));
    }

    #[test]
    fn an_exhausted_pair_budget_degrades_to_a_declared_partial_result() {
        let worker = named_thread("worker-0", 10);
        let spans = vec![
            timed("t1", "a1", &[("jpa.thread", "worker-0")], 0, 100),
            timed("t1", "a2", &[("jpa.thread", "worker-0")], 0, 100),
        ];
        let samples = vec![
            sample_by_name("worker-0", 50),
            sample_by_name("worker-0", 60),
        ];
        let report = build(
            &spans,
            &[worker],
            &[],
            &samples,
            &[],
            &PathBudget {
                max_examined_pairs: 1,
                ..PathBudget::CONSERVATIVE
            },
        );
        assert_eq!(report.partial.completeness, ResultCompliance::Partial);
        assert!(report.partial.usable);
        assert!(report
            .partial
            .failed_units
            .contains(&"cross-domain-link".to_string()));
        // 预算耗尽不是造关联的理由：行仍然只能来自真实命中。
        assert!(report.links_are_complete_for(LinkDimension::Profile));
    }

    #[test]
    fn every_row_states_its_method_basis_and_confidence() {
        let worker = named_thread("worker-0", 10);
        let holder = named_thread("aqs-holder-0", 31);
        let spans = vec![
            timed("t1", "a1", &[("jpa.thread", "worker-0")], 0, 100),
            timed(
                "t1",
                "m1",
                &[("jpa.thread", "aqs-holder-0"), ("jpa.lock.aqs", "0x2")],
                0,
                100,
            ),
            timed(
                "t2",
                "b1",
                &[
                    ("jpa.thread", "worker-0"),
                    ("jpa.method", "com.acme.Svc#run"),
                ],
                0,
                100,
            ),
        ];
        let events = vec![park(&holder, 20, 10), ownable(&holder, 30)];
        let report = build(
            &spans,
            &[worker, holder],
            &events,
            &[sample_by_name("worker-0", 50)],
            &[gc_pause(40, 10)],
            &PathBudget::CONSERVATIVE,
        );
        assert!(!report.rows.is_empty());
        assert!(report.rows.iter().all(LinkRow::carries_the_triple));
        // 正控：把依据洗空，三元组检查必须翻红——否则「全行合格」只是空跑。
        let mut broken = report.rows[0].clone();
        broken.basis = "   ".to_string();
        assert!(!broken.carries_the_triple());
        assert!(report.every_dimension_is_reported());
        assert!(report.text_is_clean());
        assert!(report.no_causal_claim());
        assert_eq!(report.causal_claims, 0);
        // 同一 Span 在同一维度最多一行，否则「分区闭合」失去量纲。
        for dimension in LinkDimension::ALL {
            let mut seen: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
            for item in report
                .rows
                .iter()
                .filter(|item| item.dimension == dimension)
            {
                assert!(
                    seen.insert(item.span_raw.as_str()),
                    "{} 维度上同一 Span 出了两行",
                    dimension.label()
                );
            }
        }
    }

    /// 官方语义约定名（`thread.name` / `thread.id`）必须与 `jpa.*` 同等有效。
    ///
    /// GD-P20 只用前者：只认 `jpa.thread` 会把它的 7 条具名 Span 全读成「名字缺失」，
    /// 于是 ghost-thread 负样本从「1 条 unlinked」膨胀成「8 条 unlinked」，而
    /// 「无法关联者保持 unlinked」这条断言看起来仍像通过。
    #[test]
    fn the_official_semantic_convention_keys_are_accepted_too() {
        let worker = named_thread("worker-0", 10);
        let spans = vec![
            timed("t1", "g1", &[("thread.name", "worker-0")], 0, 100),
            timed(
                "t1",
                "g2",
                &[("thread.name", "ghost-thread-not-present")],
                0,
                100,
            ),
            timed("t1", "g3", &[], 0, 100),
            timed("t1", "g4", &[("thread.id", "10")], 0, 100),
        ];
        let report = build(&spans, &[worker], &[], &[], &[], &PathBudget::CONSERVATIVE);
        assert_eq!(
            report.thread.observed, 2,
            "thread.name 不认就会全部改判 unlinked"
        );
        assert_eq!(report.thread.observed_unverified, 1, "快照没抓到的仍算观测");
        assert_eq!(report.thread.inferred, 1, "thread.id 同样可反查");
        assert_eq!(report.thread.unlinked, 1, "只有无键那条才该留下");
        assert_eq!(report.name_attr_missing, 2, "g3 无名无号 + g4 有名缺失");
        assert_eq!(report.name_empty, 0, "空串与不存在是两件事");
        assert_eq!(report.identity_conflicts, 0);
        assert!(report.passes_c1());
    }
}
