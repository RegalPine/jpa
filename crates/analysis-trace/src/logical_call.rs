//! 逻辑调用关系四类（WP-P6-008，JPA-04-007 §4.4、JPA-04-009 §7/§9）。
//!
//! 四类是 **同步调用 / 异步提交 / 异步执行 / 回调**，逐条必须带「关联方法 + 置信度」
//! （三元组的另两项由 domain 的 [`CorrelationMetadata`] 承载，本模块不重写）。
//!
//! 分类只从**父链 + 上下文传播标记 + 线程是否切换**三件事推出，绝不允许从时间重叠
//! 推出（§7.3 / JPA-04-009 §12.3「时间相关性不得单独证明因果」）。这条纪律在代码里
//! 落成两道：
//!
//! 1. [`relation_from_time_overlap`] 是恒 `None` 的构造函数——想「用重叠造一条关系」
//!    在类型上就没有入口；
//! 2. [`LogicalCallReport::overlap_derived_relations`] 恒为 0，并由
//!    `critical_path` 报出的重叠对数做**反空转**配对：重叠必须真的存在（否则第 1 条
//!    只是形式检查），而由它生成的关系必须是 0。
//!
//! # 父跨请求时不建关系
//!
//! 父标识被解析到了另一条 traceId 的 Span 上，就是 §7.4 说的池复用误归属。
//! 这类候选**不进模型**（计入 [`LogicalCallReport::rejected_cross_trace`]），
//! 而不是建一条低置信度的关系——「缺依据的关联不进模型」是 ADR-002 D5 的原文。

use std::collections::BTreeMap;

use jpa_domain::ids::RelationId;
use jpa_domain::kernel::{Confidence, ConfidenceLevel, QualityState};
use jpa_domain::relation::{
    CorrelationMetadata, CorrelationMethod, CorrelationType, EntityRef, EntityType,
};
use jpa_domain::trace::{
    CorrelationEvidence, CorrelationStrategy, LogicalCallKind, LogicalCallRelation, Span,
};

use crate::async_context::{attribute, propagation_is_async};
use crate::tree::TraceTree;

/// 回调类传播标记（`CompletableFuture` 的后继阶段回到别的线程执行）。
pub const CALLBACK_PROPAGATION: &str = "completion-stage";

/// 时间重叠能否单独生成一条逻辑调用关系。恒 `false`（§7.3）。
#[must_use]
pub const fn overlap_proves_a_call() -> bool {
    false
}

/// 用「只有时间重叠」的两条 Span 构造关系——**没有这条路径**。
///
/// 保留函数本体而不是只在注释里写禁令：Stage 5 的遍历断言要能调用它并确认拿到
/// `None`，将来有人想启用这条路也必须先改这个签名（改不动就是最好的护栏）。
#[must_use]
pub fn relation_from_time_overlap() -> Option<LogicalCallRelation> {
    None
}

/// 分类输入：一对「父 → 子」加上双方的线程与子侧的传播标记。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallFacts<'a> {
    /// 子 Span 的上下文传播标记原文（无属性为 `None`）
    pub propagation: Option<&'a str>,
    /// 父侧执行线程名
    pub caller_thread: Option<&'a str>,
    /// 子侧执行线程名
    pub callee_thread: Option<&'a str>,
}

/// 判定一对父子属于四类中的哪一类。
///
/// 判定顺序是有意的：先看回调标记（它可能同线程也可能跨线程），再看是否跨线程，
/// 最后才落到「同线程的异步提交但就地执行」与同步调用。
#[must_use]
pub fn classify(facts: &CallFacts<'_>) -> LogicalCallKind {
    if facts.propagation == Some(CALLBACK_PROPAGATION) {
        return LogicalCallKind::Callback;
    }
    let thread_changed = match (facts.caller_thread, facts.callee_thread) {
        (Some(before), Some(after)) => before != after,
        _ => false,
    };
    if thread_changed {
        return LogicalCallKind::AsyncExecution;
    }
    if propagation_is_async(facts.propagation.unwrap_or_default()) {
        // 有异步标记却没换线程：CallerRuns 一类的就地执行，提交确实发生了。
        return LogicalCallKind::AsyncSubmission;
    }
    LogicalCallKind::SynchronousCall
}

/// 输入。
#[derive(Debug)]
pub struct LogicalCallInput<'a> {
    /// 已解码 Span
    pub spans: &'a [Span],
    /// 已建好的树（关系只能沿它的已连边产生）
    pub tree: &'a TraceTree,
    /// 由 `critical_path` 报出的时间重叠对数（只用于反空转，不参与建关系）
    pub overlap_pairs: usize,
}

/// 四类关系的产出。
#[derive(Debug, Clone)]
pub struct LogicalCallReport {
    /// 逐条关系（每条带 kind + 三元组 + 是否跨线程）
    pub relations: Vec<LogicalCallRelation>,
    /// 四类各自条数（四类键恒在，缺类记 0——这样「一类没出现」是可断言的事实）
    pub by_kind: BTreeMap<LogicalCallKind, usize>,
    /// 由时间重叠生成的关系数——恒 0
    pub overlap_derived_relations: usize,
    /// 父被解析到另一条 traceId 而被拒绝的候选数
    pub rejected_cross_trace: usize,
    /// 因缺少原始标识而无法判定的 Span 数
    pub unclassifiable: usize,
    /// 时间重叠对数（透传自 `critical_path`，用于证明本表不是空跑）
    pub overlap_pairs: usize,
}

impl LogicalCallReport {
    /// 沿已连边逐条分类。
    #[must_use]
    pub fn build(input: &LogicalCallInput<'_>) -> Self {
        let mut by_kind = BTreeMap::new();
        for kind in LogicalCallKind::ALL {
            by_kind.insert(kind, 0usize);
        }
        let mut relations = Vec::new();
        let mut rejected_cross_trace = 0usize;
        let mut unclassifiable = 0usize;
        for child in input.spans {
            let Some(parent_id) = input.tree.parent_of(child.span_id) else {
                continue;
            };
            let Some(parent) = input.spans.iter().find(|s| s.span_id == parent_id) else {
                unclassifiable += 1;
                continue;
            };
            let child_key = input.tree.raw_key(child.span_id);
            let parent_key = input.tree.raw_key(parent.span_id);
            let (Some((child_trace, _)), Some((parent_trace, _))) = (child_key, parent_key) else {
                unclassifiable += 1;
                continue;
            };
            if child_trace != parent_trace {
                // §7.4：跨请求的父子粘连一律不认，且不降级保留。
                rejected_cross_trace += 1;
                continue;
            }
            let facts = CallFacts {
                propagation: attribute(child, "jpa.propagation"),
                caller_thread: attribute(parent, "jpa.thread"),
                callee_thread: attribute(child, "jpa.thread"),
            };
            let kind = classify(&facts);
            let thread_changed = matches!(
                (facts.caller_thread, facts.callee_thread),
                (Some(before), Some(after)) if before != after
            );
            relations.push(make_relation(kind, parent, child, thread_changed));
            *by_kind.entry(kind).or_insert(0) += 1;
        }
        Self {
            relations,
            by_kind,
            overlap_derived_relations: 0,
            rejected_cross_trace,
            unclassifiable,
            overlap_pairs: input.overlap_pairs,
        }
    }

    /// 某类的条数（未出现的类返回 0，而不是 `None`）。
    #[must_use]
    pub fn count_of(&self, kind: LogicalCallKind) -> usize {
        self.by_kind.get(&kind).copied().unwrap_or(0)
    }

    /// 每条关系是否都带齐三元组（关联方法 + 置信度 + 来源实体）。
    #[must_use]
    pub fn all_carry_the_triple(&self) -> bool {
        self.relations.iter().all(|relation| {
            relation.evidence.metadata.correlation_method != CorrelationMethod::Unknown
                && relation.evidence.metadata.confidence.value() > 0.0
                && relation.evidence.metadata.source_entity.is_resolvable()
                && relation.evidence.metadata.target_entity.is_resolvable()
        })
    }

    /// 跨线程关系是否都带了池复用反证（§7.4）。
    #[must_use]
    pub fn cross_thread_relations_carry_counter_evidence(&self) -> bool {
        self.relations.iter().all(|relation| {
            !relation.needs_reuse_counter_evidence()
                || relation
                    .evidence
                    .counter_evidence
                    .as_deref()
                    .is_some_and(|text| !text.trim().is_empty())
        })
    }

    /// 「重叠 ≠ 调用」是否成立：重叠确实存在，而由它生成的关系为 0。
    ///
    /// 两半都要——只断 `overlap_derived_relations == 0` 的话，一份没有任何重叠的
    /// 数据也能把这条护栏判绿（POC-12 通过条件 2 因此同时要求重叠数 > 0）。
    #[must_use]
    pub fn overlap_never_became_a_call(&self) -> bool {
        self.overlap_pairs > 0
            && self.overlap_derived_relations == 0
            && !overlap_proves_a_call()
            && relation_from_time_overlap().is_none()
    }

    /// 全部关系是否输出合格（含端点、上限、分区、反证四面）。
    #[must_use]
    pub fn is_well_formed(&self) -> bool {
        self.relations
            .iter()
            .all(LogicalCallRelation::is_well_formed)
            && self.overlap_derived_relations == 0
    }
}

/// 造一条关系：策略按「证据有多强」选，分区按「数据里有没有这条边」选。
fn make_relation(
    kind: LogicalCallKind,
    parent: &Span,
    child: &Span,
    thread_changed: bool,
) -> LogicalCallRelation {
    // 父边来自数据本身 ⇒ 显式上下文；这里没有按线程猜的分支（那属 jvm_link）。
    let strategy = if thread_changed {
        CorrelationStrategy::ThreadInterval
    } else {
        CorrelationStrategy::ExplicitContext
    };
    let origin = QualityState::Observed;
    let ceiling = strategy.ceiling().unwrap_or(ConfidenceLevel::Medium);
    let metadata = CorrelationMetadata::new(
        RelationId::new(),
        EntityRef::new(EntityType::Span, parent.span_id.to_string()).expect("内部 span id 恒非空"),
        EntityRef::new(EntityType::Span, child.span_id.to_string()).expect("内部 span id 恒非空"),
        CorrelationType::SequenceAssociation,
        CorrelationMethod::CallHierarchy,
        Confidence::new(ceiling.lower_bound()).expect("枚举下限恒在 [0,1]"),
    );
    let mut evidence = CorrelationEvidence::new(metadata, strategy, origin, None);
    if kind.crosses_threads() || thread_changed {
        evidence.counter_evidence = Some(crate::async_context::counter_evidence().to_string());
    }
    LogicalCallRelation {
        relation_id: RelationId::new(),
        kind,
        caller: parent.identity.clone(),
        callee: child.identity.clone(),
        thread_changed,
        evidence,
        schema_version: jpa_domain::schema_version(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::kernel::SpanId;
    use jpa_domain::trace::{ParentRelation, ParentState, SpanIdentity, SpanKind};
    use jpa_kernel::Timestamp;

    fn span(trace_raw: &str, span_raw: &str, parent_raw: Option<&str>) -> Span {
        let mut span = Span::new(
            SpanId::new(),
            jpa_domain::kernel::TraceId::new(),
            Timestamp::from_unix_millis(0),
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

    fn with(mut span: Span, worker: &str, propagation: &str) -> Span {
        span.span_attributes
            .push(("jpa.thread".to_string(), worker.to_string()));
        span.span_attributes
            .push(("jpa.propagation".to_string(), propagation.to_string()));
        span
    }

    fn facts<'a>(
        propagation: Option<&'a str>,
        caller: Option<&'a str>,
        callee: Option<&'a str>,
    ) -> CallFacts<'a> {
        CallFacts {
            propagation,
            caller_thread: caller,
            callee_thread: callee,
        }
    }

    #[test]
    fn the_four_kinds_are_distinguished_without_a_fifth_bucket() {
        assert_eq!(
            classify(&facts(None, Some("w"), Some("w"))),
            LogicalCallKind::SynchronousCall
        );
        assert_eq!(
            classify(&facts(Some("captured"), Some("http-0"), Some("http-0"))),
            LogicalCallKind::AsyncSubmission,
            "有异步标记但没换线程（CallerRuns 一类）算提交，不算执行"
        );
        assert_eq!(
            classify(&facts(Some("captured"), Some("http-0"), Some("biz-pool-0"))),
            LogicalCallKind::AsyncExecution
        );
        assert_eq!(
            classify(&facts(
                Some(CALLBACK_PROPAGATION),
                Some("http-0"),
                Some("http-0")
            )),
            LogicalCallKind::Callback,
            "回调标记优先于线程是否切换"
        );
        // 四类之外没有兜底：识别不出类别的情况根本不调用本函数（父边不存在）。
        assert_eq!(LogicalCallKind::ALL.len(), 4);
    }

    #[test]
    fn overlap_has_no_construction_path_at_all() {
        assert!(!overlap_proves_a_call());
        assert!(relation_from_time_overlap().is_none());
        for kind in LogicalCallKind::ALL {
            assert!(!kind.may_rest_on_time_overlap_alone());
            assert!(!kind.can_be_backfilled());
        }
    }

    #[test]
    fn every_relation_carries_method_confidence_and_endpoints() {
        let spans = vec![
            with(span("t1", "a1", None), "http-0", "none"),
            with(span("t1", "a2", Some("a1")), "http-0", "none"),
            with(span("t1", "a3", Some("a2")), "biz-pool-0", "captured"),
            with(span("t1", "a4", Some("a3")), "http-0", CALLBACK_PROPAGATION),
        ];
        let tree = TraceTree::build(&crate::tree::TreeInput::new(&spans));
        let report = LogicalCallReport::build(&LogicalCallInput {
            spans: &spans,
            tree: &tree,
            overlap_pairs: 12,
        });
        assert_eq!(report.relations.len(), 3);
        assert_eq!(report.count_of(LogicalCallKind::SynchronousCall), 1);
        assert_eq!(report.count_of(LogicalCallKind::AsyncExecution), 1);
        assert_eq!(report.count_of(LogicalCallKind::Callback), 1);
        assert_eq!(report.count_of(LogicalCallKind::AsyncSubmission), 0);
        assert!(report.all_carry_the_triple());
        assert!(report.cross_thread_relations_carry_counter_evidence());
        assert!(report.is_well_formed());
        assert_eq!(report.overlap_derived_relations, 0);
        assert!(report.overlap_never_became_a_call());
    }

    #[test]
    fn a_cross_trace_parent_is_rejected_rather_than_downgraded() {
        // b2 的父写成 a1（另一条请求的 Span）：本表既不建关系也不降级保留。
        let spans = vec![
            with(span("ta", "a1", None), "biz-pool-0", "none"),
            with(span("tb", "b2", Some("a1")), "biz-pool-0", "captured"),
        ];
        let tree = TraceTree::build(&crate::tree::TreeInput::new(&spans));
        let report = LogicalCallReport::build(&LogicalCallInput {
            spans: &spans,
            tree: &tree,
            overlap_pairs: 1,
        });
        assert_eq!(report.rejected_cross_trace, 1);
        assert!(report.relations.is_empty());
        assert_eq!(report.overlap_derived_relations, 0);
    }

    #[test]
    fn a_root_only_batch_yields_no_relations_but_still_counts_kinds() {
        let spans = vec![
            with(span("ta", "a1", None), "w-0", "none"),
            with(span("tb", "b1", None), "w-1", "none"),
        ];
        let tree = TraceTree::build(&crate::tree::TreeInput::new(&spans));
        let report = LogicalCallReport::build(&LogicalCallInput {
            spans: &spans,
            tree: &tree,
            overlap_pairs: 0,
        });
        assert!(report.relations.is_empty());
        for kind in LogicalCallKind::ALL {
            assert_eq!(report.count_of(kind), 0, "{kind:?} 的键必须存在");
        }
        // 重叠为 0 时「重叠≠调用」这条判定不能被判绿——它需要真实重叠作反空转。
        assert!(!report.overlap_never_became_a_call());
    }

    #[test]
    fn an_unidentified_thread_pair_is_not_read_as_a_thread_change() {
        // 任一侧线程名缺失 ⇒ 不知道有没有换线程，绝不能默认「换了」。
        let mut parent = span("t1", "a1", None);
        parent
            .span_attributes
            .push(("jpa.propagation".to_string(), "captured".to_string()));
        let mut child = span("t1", "a2", Some("a1"));
        child
            .span_attributes
            .push(("jpa.propagation".to_string(), "captured".to_string()));
        assert_eq!(
            classify(&facts(Some("captured"), None, Some("w"))),
            LogicalCallKind::AsyncSubmission,
            "父线程未知时不得判成异步执行"
        );
        let tree = TraceTree::build(&crate::tree::TreeInput::new(&[
            parent.clone(),
            child.clone(),
        ]));
        let report = LogicalCallReport::build(&LogicalCallInput {
            spans: &[parent, child],
            tree: &tree,
            overlap_pairs: 3,
        });
        assert_eq!(report.relations.len(), 1);
        assert!(!report.relations[0].thread_changed);
    }
}
