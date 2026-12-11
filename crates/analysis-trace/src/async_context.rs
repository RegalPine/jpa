//! 异步上下文关联（WP-P6-007，JPA-04-007 §7.4/§8、JPA-04-009 §8/§9）。
//!
//! 本模块回答的是「一次请求的执行被线程池切成了几段」，而它最容易被做错的地方
//! 恰好是 §7.4 的硬禁令：**线程池复用不得造成跨请求错误归属**。做法上的关键选择
//! 只有一个——**请求归属永远来自 Span 自己的 traceId，永远不来自它落在哪个线程上**。
//! 一旦允许「同一 worker = 同一请求」，GD-P25 的 C3 负样本（同一 `biz-pool-0` 先后
//! 服务两个 traceId）就会把两个请求粘成一条链。
//!
//! | 纪律 | 出处 | 本模块的机器形式 |
//! |---|---|---|
//! | 线程身份不能证明请求归属 | §7.4 | [`thread_identity_proves_request_context`] 恒 `false` |
//! | 只有线程证据时置信度封顶 MEDIUM | §7.4 | [`attribution_ceiling`] 复用 `PoolReuseConstraint::CEILING` |
//! | 按线程的跨请求归属必须带反证 | §7.4 | [`counter_evidence`] 直接取 domain 原文，不另写一份 |
//! | 提交/执行是两个时刻，缺一个就不算队列等待 | §9.3 | [`AsyncContextReport::queue_wait_is_absent`] |
//! | 断链要如实报告，不得当根 | §8.4 | 交给 `tree` 的 [`ChainOutcome`]，本模块只汇总 |
//!
//! # 为什么 `submitted_at` 在离线批次里通常是 `None`
//!
//! 「任务提交时刻」需要提交事件（executor 插桩或 JFR 的 `jdk.VirtualThreadSubmitFailed`
//! 一类），OTLP Span 里没有这一项。本模块**不接受**用「父 Span 的开始时间」代替它——
//! 那等于把「父开始执行」当成「子任务入队」，两者之间还夹着业务代码，得出的
//! 「队列等待」是纯噪声（§9.3 的四类等待必须区分）。因此离线批次的正常输出是
//! 「链接成立、队列等待不可算」，缺口气本身要报出来。

use std::collections::BTreeMap;

use jpa_domain::ids::RelationId;
use jpa_domain::kernel::{Confidence, ConfidenceLevel};
use jpa_domain::relation::{
    CorrelationMetadata, CorrelationMethod, CorrelationType, EntityRef, EntityType,
};
use jpa_domain::thread::{PoolReuseConstraint, Thread as ThreadEntity};
use jpa_domain::trace::{AsyncCarrierKind, AsyncContextLink, Span};

use crate::tree::{ChainOutcome, TraceTree};

/// 表示「这条 Span 的上下文是异步传播过来的」的六种标记值。
///
/// 与 GD-P25 实测一致：`jpa.propagation ∈ {captured, completion-stage, explicit,
/// http_header, origin, link_only}`，本批数据里共 114 条（其余是 `none` 或属性缺失）。
/// 这张表是**白名单**而不是黑名单：认不出的标记一律不进异步集合，宁可少算。
pub const ASYNC_PROPAGATION_TAGS: [&str; 6] = [
    "captured",
    "completion-stage",
    "explicit",
    "http_header",
    "origin",
    "link_only",
];

/// 该上下文传播标记是否代表一次异步交接。
#[must_use]
pub fn propagation_is_async(value: &str) -> bool {
    ASYNC_PROPAGATION_TAGS.contains(&value)
}

/// 线程身份能否证明请求归属。恒 `false`（§7.4）。
#[must_use]
pub const fn thread_identity_proves_request_context() -> bool {
    false
}

/// 归属置信度上限：有显式上下文才允许 `HIGH`，否则按 domain 的池复用上限。
///
/// 上限的数值与反证措辞都**不在本层重写**——它们住在 `PoolReuseConstraint`，
/// 这里只做选择。重写一份就会出现「分析层说 HIGH、domain 说 MEDIUM」的分裂
/// （风险表 R-61 针对的正是这种第二套判定）。
#[must_use]
pub fn attribution_ceiling(explicit_context: bool) -> ConfidenceLevel {
    if explicit_context {
        return ConfidenceLevel::High;
    }
    PoolReuseConstraint::CEILING
}

/// 按线程归属时必须随结论输出的反证条件（原文取自 domain）。
#[must_use]
pub fn counter_evidence() -> &'static str {
    PoolReuseConstraint::counter_evidence_wording()
}

/// 从 Span 属性里取一个字符串值（属性名与 POC-12 生成器一致）。
#[must_use]
pub fn attribute<'a>(span: &'a Span, key: &str) -> Option<&'a str> {
    span.span_attributes
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

/// 按候选键顺序取第一个**存在**的属性值（存在但为空串也算存在）。
///
/// 线程身份属性在本仓库里有两代写法：POC-12 自产导出器用 `jpa.thread` / `jpa.tid`，
/// GD-P20 合成件用官方语义约定名 `thread.name`（无 tid）。只认前者会把 GD-P20 的
/// 7 条具名 Span 全读成「名字缺失」，推断侧与 unlinked 侧同时虚高。这与
/// `tests/fixtures/scripts/otlp-census.py` 的 `THREAD_NAME_KEYS` / `THREAD_ID_KEYS`
/// 双键口径保持一致。
///
/// 「存在但为空」必须与「不存在」可分：空串是虚拟线程的匿名命名（显式缺失），
/// 不存在是根本没记（无键），两者在分区里进不同的计数。
#[must_use]
pub fn attribute_any<'a>(span: &'a Span, keys: &[&str]) -> Option<&'a str> {
    keys.iter().filter_map(|key| attribute(span, key)).next()
}

/// 载体类型判定（JPA-04-007 §4.4 四类）。
///
/// 两条通道一起看：传播标记说明「交接方式」，worker 线程名说明「谁在执行」。
/// 两者都不给时才落 [`AsyncCarrierKind::Unknown`]——那是一条**不合格**的链接，
/// 计数会进 [`AsyncContextReport::carrier_unidentified`]，不会被静默丢掉。
#[must_use]
pub fn carrier_of(propagation: Option<&str>, worker: Option<&str>) -> AsyncCarrierKind {
    let worker = worker.unwrap_or_default();
    if worker.contains("ForkJoinPool") || worker.starts_with("fjp-") {
        return AsyncCarrierKind::ForkJoinPool;
    }
    match propagation {
        Some("completion-stage") => AsyncCarrierKind::CompletableFuture,
        Some("captured") | Some("explicit") => AsyncCarrierKind::Executor,
        Some("link_only") | Some("origin") | Some("http_header") => AsyncCarrierKind::Executor,
        _ => AsyncCarrierKind::Unknown,
    }
}

/// 一个池复用负样本声明：同一个 worker 先后服务了两个 traceId。
///
/// 这是**输入**而不是判定结果——由夹具的负样本声明提供（GD-P25 的 groundtruth 里
/// 有 6 条）。本模块不需要真值也能工作：`cases` 为空时 [`AsyncContextReport::passes_c3`]
/// 判不过，因为它无法证明「负样本被跑过」，这正是「不接受空转」的写法。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolReuseCase {
    /// 样本标识
    pub key: String,
    /// 被复用的 worker（线程名原文）
    pub worker: String,
    /// 先到的请求
    pub trace_a: String,
    /// 后到的请求
    pub trace_b: String,
}

/// 一个 worker 上观测到的复用事实（纯由数据导出，不需要真值）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerReuse {
    /// worker 线程名
    pub worker: String,
    /// 该 worker 服务过的不同 traceId 数
    pub trace_count: usize,
    /// 该 worker 上的 Span 数
    pub span_count: usize,
}

/// 一条跨请求错误归属。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Misattribution {
    /// 命中的负样本标识
    pub case: String,
    /// 被错挂的 Span（原始 id）
    pub span_raw: String,
    /// 它被挂到的父（原始 id）
    pub parent_raw: String,
    /// 父属于哪个请求
    pub parent_trace: String,
    /// Span 自己属于哪个请求
    pub span_trace: String,
}

/// 输入。
#[derive(Debug)]
pub struct AsyncInput<'a> {
    /// 已解码的 Span
    pub spans: &'a [Span],
    /// 已建好的树（归属与上溯都从它取，避免第二套父链实现）
    pub tree: &'a TraceTree,
    /// 线程实体索引：提供「线程名 → 实体身份」。查不到即 `None`（不猜身份）
    pub threads: &'a [ThreadEntity],
    /// 池复用负样本声明
    pub cases: &'a [PoolReuseCase],
}

/// 异步上下文的分析结果。
#[derive(Debug, Clone)]
pub struct AsyncContextReport {
    /// 带异步传播标记的 Span 数
    pub async_span_count: usize,
    /// 其中可沿父链上溯到根的条数（C4 的「可追踪」口径）
    pub traceable_to_root: usize,
    /// 其中父确实缺失的条数（归 C5 管，不算断链结论也不冒充根）
    pub broken_chain: usize,
    /// 上溯超限（环/超深）条数
    pub too_deep: usize,
    /// 观测到的复用 worker 数（`trace_count > 1`）
    pub reuse_worker_count: usize,
    /// 逐条复用事实，按 worker 名排序
    pub reuse_groups: Vec<WorkerReuse>,
    /// 建立的异步链接（每条带三元组与载体类型）
    pub links: Vec<AsyncContextLink>,
    /// 跨请求错误归属清单（**期望为空**）
    pub misattributed: Vec<Misattribution>,
    /// 负样本声明的组数
    pub sample_groups: usize,
    /// 同一 worker 上的跨请求 Span 对数（负样本必须真的存在，否则判不过）
    pub same_worker_span_pairs: usize,
    /// 载体类型判不出（`Unknown`）的链接数
    pub carrier_unidentified: usize,
    /// 提交时刻可算的链接数（离线批次通常为 0，这个 0 是事实而不是缺陷）
    pub queue_wait_computable: usize,
}

impl AsyncContextReport {
    /// 建立异步链接、导出复用事实、并核对负样本上的误归属。
    #[must_use]
    pub fn build(input: &AsyncInput<'_>) -> Self {
        let thread_id_of: BTreeMap<&str, jpa_domain::ids::ThreadId> = input
            .threads
            .iter()
            .filter_map(|entity| entity.thread_name.as_deref().map(|name| (name, entity.id)))
            .collect();
        let mut by_raw: BTreeMap<&str, Vec<&Span>> = BTreeMap::new();
        for span in input.spans {
            if let Some((_, span_raw)) = input.tree.raw_key(span.span_id) {
                by_raw.entry(span_raw).or_default().push(span);
            }
        }
        let mut links = Vec::new();
        let mut async_span_count = 0usize;
        let mut traceable = 0usize;
        let mut broken = 0usize;
        let mut too_deep = 0usize;
        let mut carrier_unidentified = 0usize;
        let mut queue_wait_computable = 0usize;
        for span in input.spans {
            let Some(propagation) = attribute(span, "jpa.propagation") else {
                continue;
            };
            if !propagation_is_async(propagation) {
                continue;
            }
            async_span_count += 1;
            match input.tree.chain_to_root(span.span_id) {
                ChainOutcome::ReachesRoot { .. } => traceable += 1,
                ChainOutcome::BrokenAt { .. } => broken += 1,
                ChainOutcome::TooDeep => too_deep += 1,
                ChainOutcome::Unindexed => {}
            }
            let worker = attribute(span, "jpa.thread");
            let carrier = carrier_of(Some(propagation), worker);
            if carrier == AsyncCarrierKind::Unknown {
                carrier_unidentified += 1;
            }
            // 提交侧 = 父 Span 的执行线程（父确实存在时才有，不虚构）。
            let parent_id = input.tree.parent_of(span.span_id);
            let parent_span = parent_id.and_then(|pid| {
                input
                    .spans
                    .iter()
                    .find(|candidate| candidate.span_id == pid)
            });
            let submitting_thread = parent_span.and_then(|p| attribute(p, "jpa.thread"));
            let cross_thread = match (submitting_thread, worker) {
                (Some(before), Some(after)) => before != after,
                _ => false,
            };
            let explicit_context = parent_span.is_some();
            let confidence = if explicit_context {
                ConfidenceLevel::High
            } else {
                PoolReuseConstraint::CEILING
            };
            let link = make_link(
                span,
                parent_span,
                carrier,
                confidence,
                &thread_id_of,
                submitting_thread,
                worker,
            );
            links.push(link);
            if cross_thread {
                // 跨线程交接才谈得上队列等待；时刻缺一即不可算（§9.3）。
                let last = links.last_mut().expect("刚 push");
                if last.queue_wait().is_some() {
                    queue_wait_computable += 1;
                }
            }
        }
        let reuse_groups = reuse_groups(input.spans, input.tree);
        let reuse_worker_count = reuse_groups.iter().filter(|g| g.trace_count > 1).count();
        let mut same_worker_span_pairs = 0usize;
        let mut misattributed = Vec::new();
        for case in input.cases {
            let group_a = span_ids_of(input.spans, input.tree, &case.trace_a);
            let group_b = span_ids_of(input.spans, input.tree, &case.trace_b);
            let on_worker = |ids: &Vec<(String, String)>| {
                ids.iter()
                    .filter(|(span_raw, _)| {
                        input
                            .spans
                            .iter()
                            .find(|s| {
                                input
                                    .tree
                                    .raw_key(s.span_id)
                                    .is_some_and(|(_, raw)| raw == span_raw)
                            })
                            .is_some_and(|s| attribute(s, "jpa.thread") == Some(&case.worker))
                    })
                    .count()
            };
            same_worker_span_pairs += on_worker(&group_a).min(on_worker(&group_b));
            // 误归属定义（与 POC-12 同一条）：一侧 Span 的父被挂到了另一侧的 Span 集合。
            for (label, own, other) in [
                ("trace_b", &group_b, &group_a),
                ("trace_a", &group_a, &group_b),
            ] {
                for (span_raw, _) in own {
                    let Some(span) = input.spans.iter().find(|s| {
                        input
                            .tree
                            .raw_key(s.span_id)
                            .is_some_and(|(_, raw)| raw == span_raw)
                    }) else {
                        continue;
                    };
                    let Some(parent_id) = input.tree.parent_of(span.span_id) else {
                        continue;
                    };
                    let parent_raw = input
                        .tree
                        .raw_key(parent_id)
                        .map(|(_, raw)| raw.clone())
                        .unwrap_or_default();
                    if other.iter().any(|(raw, _)| *raw == parent_raw) {
                        misattributed.push(Misattribution {
                            case: format!("{}({})", case.key, label),
                            span_raw: span_raw.clone(),
                            parent_raw,
                            parent_trace: if label == "trace_b" {
                                case.trace_a.clone()
                            } else {
                                case.trace_b.clone()
                            },
                            span_trace: if label == "trace_b" {
                                case.trace_b.clone()
                            } else {
                                case.trace_a.clone()
                            },
                        });
                    }
                }
            }
        }
        Self {
            async_span_count,
            traceable_to_root: traceable,
            broken_chain: broken,
            too_deep,
            reuse_worker_count,
            reuse_groups,
            links,
            misattributed,
            sample_groups: input.cases.len(),
            same_worker_span_pairs,
            carrier_unidentified,
            queue_wait_computable,
        }
    }

    /// 跨请求误归属条数（C3 的判红数）。
    #[must_use]
    pub fn cross_request_misattribution_count(&self) -> usize {
        self.misattributed.len()
    }

    /// C3 是否通过：负样本真的存在 + 误归属为 0。
    #[must_use]
    pub fn passes_c3(&self) -> bool {
        self.sample_groups > 0
            && self.same_worker_span_pairs > 0
            && self.cross_request_misattribution_count() == 0
    }

    /// C4 是否通过：异步集合非空，且「可上溯 + 断链 + 超限」覆盖全部异步 Span。
    ///
    /// 三条之和必须等于 `async_span_count`，否则说明有一类 Span 既没算可追踪
    /// 也没算断链——那是把缺口藏进了分母。
    #[must_use]
    pub fn passes_c4(&self) -> bool {
        self.async_span_count > 0
            && self.traceable_to_root + self.broken_chain + self.too_deep == self.async_span_count
    }

    /// 队列等待是否整体不可算（缺口气是否可见）。
    #[must_use]
    pub fn queue_wait_is_absent(&self) -> bool {
        self.queue_wait_computable == 0
            && self
                .links
                .iter()
                .all(|link| !link.queue_wait_is_computable() && link.queue_wait().is_none())
    }

    /// 每条跨线程链接是否都带了反证条件与三元组。
    #[must_use]
    pub fn counter_evidence_is_attached(&self) -> bool {
        self.links.iter().all(|link| {
            link.requires_reuse_counter_evidence()
                == (link.submitting_thread != link.executing_thread
                    && link.carrier.worker_may_differ_from_submitter())
        })
    }

    /// 是否存在「线程相同就当成同一请求」的实现痕迹：本表把所有 worker 复用组都
    /// 报成多请求，因此**任何一条链接都不许只凭线程相等来断定归属**。
    #[must_use]
    pub fn attribution_ignores_worker_identity(&self) -> bool {
        !thread_identity_proves_request_context()
            && self.misattributed.is_empty()
            && self.reuse_worker_count > 0
    }
}

/// 按 worker 线程名汇总「同一线程服务了几个 traceId」。
#[must_use]
pub fn reuse_groups(spans: &[Span], tree: &TraceTree) -> Vec<WorkerReuse> {
    let mut grouped: BTreeMap<&str, (std::collections::BTreeSet<String>, usize)> = BTreeMap::new();
    for span in spans {
        let Some(worker) = attribute(span, "jpa.thread").filter(|name| !name.is_empty()) else {
            continue;
        };
        let Some((trace_raw, _)) = tree.raw_key(span.span_id) else {
            continue;
        };
        let entry = grouped.entry(worker).or_default();
        entry.0.insert(trace_raw.clone());
        entry.1 += 1;
    }
    grouped
        .into_iter()
        .map(|(worker, (traces, count))| WorkerReuse {
            worker: worker.to_string(),
            trace_count: traces.len(),
            span_count: count,
        })
        .collect()
}

/// 某请求（traceId 原文）在本批数据里的 Span 集合。
fn span_ids_of(spans: &[Span], tree: &TraceTree, trace_raw: &str) -> Vec<(String, String)> {
    spans
        .iter()
        .filter_map(|span| {
            tree.raw_key(span.span_id)
                .filter(|(trace, _)| trace == trace_raw)
                .map(|(trace, span_id)| (span_id.clone(), trace.clone()))
        })
        .collect()
}

/// 造一条 [`AsyncContextLink`]。
fn make_link(
    span: &Span,
    parent: Option<&Span>,
    carrier: AsyncCarrierKind,
    confidence: ConfidenceLevel,
    thread_id_of: &BTreeMap<&str, jpa_domain::ids::ThreadId>,
    submitting_thread: Option<&str>,
    executing_thread: Option<&str>,
) -> AsyncContextLink {
    let source = parent
        .map(|p| p.span_id)
        .unwrap_or(span.span_id)
        .to_string();
    let target = span.span_id.to_string();
    let metadata = CorrelationMetadata::new(
        RelationId::new(),
        EntityRef::new(EntityType::Span, source).unwrap_or_else(|| {
            EntityRef::new(EntityType::Span, "unknown").expect("非空 id 必然可构造")
        }),
        EntityRef::new(EntityType::Span, target).expect("span id 非空"),
        CorrelationType::TemporalPrecedence,
        if parent.is_some() {
            CorrelationMethod::CallHierarchy
        } else {
            CorrelationMethod::ThreadContext
        },
        Confidence::new(confidence.lower_bound()).expect("下限取值恒在 [0,1]"),
    );
    AsyncContextLink {
        link_id: RelationId::new(),
        carrier,
        carrier_identity: attribute(span, "jpa.executor").map(ToString::to_string),
        submitting_span: parent.and_then(|p| p.identity.clone()),
        submitting_thread: submitting_thread
            .and_then(|name| thread_id_of.get(name))
            .copied(),
        executing_thread: executing_thread
            .and_then(|name| thread_id_of.get(name))
            .copied(),
        task_identity: attribute(span, "jpa.task").map(ToString::to_string),
        // 提交时刻需要提交事件，离线批次没有——保持 `None` 而不是拿父的开始时间凑。
        submitted_at: None,
        execution_started_at: Some(span.start_time.clone()),
        correlation: metadata,
        schema_version: jpa_domain::schema_version(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::kernel::TraceId;
    use jpa_kernel::Timestamp;

    fn ts(millis: i64) -> Timestamp {
        Timestamp::from_unix_millis(millis)
    }

    fn span(trace_raw: &str, span_raw: &str, parent_raw: Option<&str>) -> Span {
        use jpa_domain::trace::{ParentRelation, ParentState, SpanIdentity, SpanKind};

        let mut span = Span::new(
            jpa_domain::kernel::SpanId::new(),
            TraceId::new(),
            ts(1_000),
            SpanKind::Internal,
        );
        span.identity = SpanIdentity::new(trace_raw, span_raw, span.span_id);
        span.parent = match parent_raw {
            Some(parent) => ParentRelation {
                state: ParentState::ParentPresent,
                parent_internal_id: None,
                parent_span_id_raw: Some(parent.to_string()),
                parent_trace_id_raw: Some(trace_raw.to_string()),
            },
            None => ParentRelation::root(),
        };
        span
    }

    fn with_attrs(mut span: Span, worker: Option<&str>, propagation: &str) -> Span {
        span.span_attributes
            .push(("jpa.propagation".to_string(), propagation.to_string()));
        if let Some(worker) = worker {
            span.span_attributes
                .push(("jpa.thread".to_string(), worker.to_string()));
        }
        span
    }

    fn tree_of(spans: &[Span]) -> TraceTree {
        TraceTree::build(&crate::tree::TreeInput::new(spans))
    }

    #[test]
    fn a_worker_never_proves_request_identity() {
        assert!(!thread_identity_proves_request_context());
        assert_eq!(PoolReuseConstraint::CEILING, ConfidenceLevel::Medium);
        assert!(ConfidenceLevel::High > attribution_ceiling(false));
        assert_eq!(attribution_ceiling(true), ConfidenceLevel::High);
        assert!(counter_evidence().contains("跨请求错误归属"));
    }

    #[test]
    fn the_async_marker_whitelist_is_exact() {
        for tag in ASYNC_PROPAGATION_TAGS {
            assert!(propagation_is_async(tag), "{tag} 应算异步交接");
        }
        for not_async in ["none", "", "synchronous", "Captured"] {
            assert!(
                !propagation_is_async(not_async),
                "{not_async} 不得进异步集合（大小写敏感、未知不放行）"
            );
        }
    }

    #[test]
    fn carrier_choice_prefers_the_executing_pool() {
        assert_eq!(
            carrier_of(Some("captured"), Some("fjp-worker-0")),
            AsyncCarrierKind::ForkJoinPool,
            "work-stealing 池的 worker 必须落 ForkJoinPool，否则 §7.4 的复用风险被低估"
        );
        assert_eq!(
            carrier_of(Some("completion-stage"), Some("biz-pool-0")),
            AsyncCarrierKind::CompletableFuture
        );
        assert_eq!(
            carrier_of(Some("captured"), Some("biz-pool-0")),
            AsyncCarrierKind::Executor
        );
        assert_eq!(carrier_of(None, None), AsyncCarrierKind::Unknown);
    }

    #[test]
    fn reuse_groups_are_derived_from_the_data_alone() {
        let spans = vec![
            with_attrs(span("ta", "a1", None), Some("biz-pool-0"), "captured"),
            with_attrs(span("tb", "b1", None), Some("biz-pool-0"), "captured"),
            with_attrs(span("tc", "c1", None), Some("solo-0"), "none"),
        ];
        let groups = reuse_groups(&spans, &tree_of(&spans));
        let worker = groups
            .iter()
            .find(|group| group.worker == "biz-pool-0")
            .expect("biz-pool-0 在表里");
        assert_eq!(worker.trace_count, 2, "同一 worker 服务两个请求");
        assert_eq!(worker.span_count, 2);
        let solo = groups
            .iter()
            .find(|group| group.worker == "solo-0")
            .expect("solo-0 在表里");
        assert_eq!(solo.trace_count, 1);
    }

    #[test]
    fn a_two_trace_pool_case_yields_no_cross_request_leak() {
        // C3 负样本的最小复现：同一 worker 各跑一个 traceA / traceB 的 Span，
        // 父链都在自己请求内 ⇒ 误归属 0，但负样本必须被认出来（否则是空转）。
        let spans = vec![
            with_attrs(span("ta", "a1", None), Some("biz-pool-0"), "captured"),
            with_attrs(
                span("ta", "a2", Some("a1")),
                Some("biz-pool-0"),
                "completion-stage",
            ),
            with_attrs(span("tb", "b1", None), Some("biz-pool-0"), "captured"),
            with_attrs(
                span("tb", "b2", Some("b1")),
                Some("biz-pool-0"),
                "completion-stage",
            ),
        ];
        let tree = tree_of(&spans);
        let cases = vec![PoolReuseCase {
            key: "reuse-0".to_string(),
            worker: "biz-pool-0".to_string(),
            trace_a: "ta".to_string(),
            trace_b: "tb".to_string(),
        }];
        let report = AsyncContextReport::build(&AsyncInput {
            spans: &spans,
            tree: &tree,
            threads: &[],
            cases: &cases,
        });
        assert_eq!(report.sample_groups, 1);
        assert_eq!(report.same_worker_span_pairs, 2, "两对各 1 条同 worker");
        assert_eq!(report.cross_request_misattribution_count(), 0);
        assert!(report.passes_c3());
        assert_eq!(report.async_span_count, 4, "四条都带了异步标记");
        assert!(report.passes_c4());
        assert!(report.attribution_ignores_worker_identity());
    }

    #[test]
    fn a_parent_attached_to_another_request_is_reported_as_a_leak() {
        // 反向用例：把 b2 的父改成 a1（跨请求粘连），本表必须报出来。
        // 这条断言的作用是证明上一个测试不是「恒真判定」。
        let spans = vec![
            with_attrs(span("ta", "a1", None), Some("biz-pool-0"), "captured"),
            with_attrs(span("tb", "b2", Some("a1")), Some("biz-pool-0"), "captured"),
        ];
        let tree = tree_of(&spans);
        let cases = vec![PoolReuseCase {
            key: "reuse-0".to_string(),
            worker: "biz-pool-0".to_string(),
            trace_a: "ta".to_string(),
            trace_b: "tb".to_string(),
        }];
        let report = AsyncContextReport::build(&AsyncInput {
            spans: &spans,
            tree: &tree,
            threads: &[],
            cases: &cases,
        });
        assert_eq!(report.cross_request_misattribution_count(), 1);
        assert!(!report.passes_c3());
        let leak = &report.misattributed[0];
        assert_eq!(
            (leak.span_raw.as_str(), leak.parent_raw.as_str()),
            ("b2", "a1")
        );
        assert_eq!(leak.parent_trace, "ta");
        assert_eq!(leak.span_trace, "tb");
    }

    #[test]
    fn an_empty_case_list_does_not_pass_the_gate() {
        // 不接受空转：没有负样本时 C3 判不过，而不是「误归属 0 ⇒ 通过」。
        let spans = vec![with_attrs(span("ta", "a1", None), Some("w-0"), "captured")];
        let tree = tree_of(&spans);
        let report = AsyncContextReport::build(&AsyncInput {
            spans: &spans,
            tree: &tree,
            threads: &[],
            cases: &[],
        });
        assert_eq!(report.sample_groups, 0);
        assert!(!report.passes_c3());
    }

    #[test]
    fn queue_wait_stays_absent_without_a_submission_event() {
        // §9.3：没有提交时刻就没有队列等待，绝不用父的开始时间补一个。
        let spans = vec![
            with_attrs(span("ta", "a1", None), Some("biz-pool-0"), "captured"),
            with_attrs(
                span("ta", "a2", Some("a1")),
                Some("biz-pool-1"),
                "completion-stage",
            ),
        ];
        let tree = tree_of(&spans);
        let report = AsyncContextReport::build(&AsyncInput {
            spans: &spans,
            tree: &tree,
            threads: &[],
            cases: &[],
        });
        assert_eq!(report.links.len(), 2);
        assert!(report.queue_wait_is_absent());
        assert_eq!(report.queue_wait_computable, 0);
        for link in &report.links {
            assert!(link.submitted_at.is_none(), "提交时刻不得被推断出来");
            assert!(!link.queue_wait_is_computable());
        }
    }

    #[test]
    fn a_thread_entity_index_is_the_only_source_of_thread_identity() {
        // 线程名查不到实体时保持 `None`：分析层不分配身份，那是平台侧的事。
        let spans = vec![with_attrs(
            span("ta", "a1", None),
            Some("ghost-0"),
            "captured",
        )];
        let tree = tree_of(&spans);
        let report = AsyncContextReport::build(&AsyncInput {
            spans: &spans,
            tree: &tree,
            threads: &[],
            cases: &[],
        });
        assert!(report
            .links
            .iter()
            .all(|link| link.executing_thread.is_none()));
        assert_eq!(report.links.len(), 1);
    }
}
