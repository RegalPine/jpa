//! GD-P25 / GD-P20 的**逐数字**对账（P6 计划 §Stage 5 验收 + §Test Plan「异步与 Trace」行）。
//!
//! # 这里验的是关联语义，不是解码
//!
//! 期望值全部是 `tests/golden/trace/GD-P25-jdk21-otlp-json-spans.yaml` 里人工核对后
//! 写死的字面量，实测值由 `tests/common` 的仅测试读取器从**入库夹具**算出。两端不同源
//! （R-23 / PD-24），也不得回读 `parser-otel`——架构守护禁止 `analysis-*` → `parser-*`。
//! 端到端链路（OTLP 字节 → IR → domain）的对账在 `parser-otel/tests/real_dump.rs`。
//!
//! # 覆盖的四条护栏
//!
//! | 护栏 | 用例 | golden 锚点 |
//! |---|---|---|
//! | 已观测 / 推断 / 未关联分区 | `c1_partitions_match_the_golden_buckets` | C1 `150/6/0/156` |
//! | 时间重叠 ≠ 调用 | `c2_overlap_is_counted_but_never_becomes_an_edge` | C2 `242/242/0` |
//! | 池复用不跨请求误归属 | `c3_pool_reuse_yields_no_cross_request_misattribution` | C3 `6/6/0` |
//! | 孤儿 parent 不造虚拟根、缺失不补齐 | `c5_missing_parents_are_neither_filled_nor_roots` | C5 `6/0/0/PARTIAL` |
//!
//! # 本轮**没有**在这里做的事（不得被读成已做）
//!
//! S4（JFR 锁事件归属 115/354/3）与 S5 的多证据臂（16/3）要喂 `jdk.*.txt` 的 JFR 文本
//! 事件与 gc.log，本文件的读取器不覆盖那两类；那两处的逐数对账留在 POC-12 报告，
//! 本 crate 侧只由 `jvm_link.rs` 的内联单测在构造输入上验语义。GD-P20 的跨来源
//! `unresolvable_thread_name_count` 依 sidecar 口径属 `expected_cross_source`，这里用
//! 「空快照」这条同窗输入复现 ghost-thread 保持 unlinked。

#![forbid(unsafe_code)]

mod common;

use std::collections::BTreeMap;

use common::{
    dropped_span_ids, gd_p20_otlp, gd_p25_otlp, groundtruth, jcmd_snapshot, jstack_header_names,
    jstack_indexable_names, jstack_snapshot, jstack_threads, jstack_threads_both, otlp_spans,
    ownable_entries, ownable_section_count, pool_reuse_cases, read_json, read_text,
};
use jpa_analysis_trace::async_context::{AsyncContextReport, AsyncInput, PoolReuseCase};
use jpa_analysis_trace::critical_path::{CriticalPathInput, CriticalPathReport, PathBudget};
use jpa_analysis_trace::jvm_link::{
    JvmLinkInput, JvmLinkReport, LinkDimension, LABEL_LOCK_MULTI, LABEL_LOCK_SINGLE,
    LABEL_THREAD_ID_INFERRED, LABEL_THREAD_NAME, LABEL_THREAD_NAME_UNVERIFIED, NO_LINK,
};
use jpa_analysis_trace::logical_call::{LogicalCallInput, LogicalCallReport};
use jpa_analysis_trace::tree::{TraceTree, TreeInput};
use jpa_domain::thread::PoolReuseConstraint;
use jpa_domain::trace::{Span, TraceCompleteness};

/// golden 的字面量：结构面（A 臂 `otlp-census.py` 实测）。
const SPAN_TOTAL: usize = 180;
const ROOT_COUNT: usize = 90;
const NON_ROOT_COUNT: usize = 90;
const ATTACHED_EDGES: usize = 84;
const DANGLING_PARENTS: usize = 6;

/// golden 的字面量：C1 的四分区与两个缺口计数。
const C1_OBSERVED: usize = 150;
const C1_OBSERVED_UNVERIFIED: usize = 59;
const C1_INFERRED: usize = 6;
const C1_UNLINKED: usize = 0;
const C1_ROWS: usize = 156;
const NAME_ATTR_MISSING: usize = 6;
const NAME_EMPTY: usize = 24;
const IDENTITY_CONFLICTS: usize = 0;

/// golden 的字面量：C2 / C3 / C4 / C5。
const C2_OVERLAP_PAIRS: usize = 242;
const C2_CROSS_TRACE: usize = 242;
const C2_EDGES: usize = 0;
const C3_SAMPLE_GROUPS: usize = 6;
const C3_SAME_WORKER_PAIRS: usize = 6;
const C4_ASYNC_SPANS: usize = 114;
const C4_TRACEABLE: usize = 108;
const C4_BROKEN: usize = 6;
const C5_FILLED: usize = 0;
const C5_SYNTHESIZED: usize = 0;

/// golden 的字面量：S3 方法维与插桩事件。
const METHOD_SPANS: usize = 174;
const EVENTS_LEGAL: usize = 12;
const SPANS_WITH_EVENTS: usize = 6;
const LOCK_CLAIMING_SPANS: usize = 19;

/// golden 的字面量：jstack 侧。
const JSTACK_L1_THREADS: usize = 49;
const JSTACK_L2_THREADS: usize = 48;
const JSTACK_OWNABLE_ENTRIES: usize = 2;
/// golden 的 `ownable_sections`：jstack-l-1 34 / jstack-l-2 33，jcmd 两份恒 0。
const JSTACK_L1_OWNABLE_SECTIONS: usize = 34;
const JSTACK_L2_OWNABLE_SECTIONS: usize = 33;
/// 带 `#javaThreadId` 的可交叉核对头数（与 threads= 是两个口径：差的那 15/15 条是
/// `"GC Thread#7"` / `"VM Thread"` 类 JVM 内部线程）。
const JSTACK_L1_INDEXABLE: usize = 34;
const JSTACK_L2_INDEXABLE: usize = 33;

/// C5 的六对悬空父子（spanId → parentSpanId），逐对字面量。
const ORPHAN_PAIRS: [(&str, &str); 6] = [
    ("26ddbcda6a262dc9", "22510aef45301e6a"),
    ("51a2328e90b2020a", "93b152a4314f0a63"),
    ("7c3a915947be6836", "86e55c22859bf505"),
    ("96c82540df8b06b5", "ef83e24b61520bdd"),
    ("c1754131ac4fcfcd", "e4ec408874cc1911"),
    ("eeec20a4a8010162", "5da9a04d36ed570d"),
];

/// C1 推断侧的六条成员（`otlp-census.py --tid-rows` 双臂复算，见 golden 的口径更正块）。
const TID_INFERRED: [(&str, &str); 6] = [
    ("03c67287b153b42f", "fjp-worker-0"),
    ("0cd4fd0ecb8dba7d", "fjp-worker-0"),
    ("2e1f9f8698c47c83", "fjp-worker-0"),
    ("486990fa865a5978", "fjp-worker-0"),
    ("6f7dbfba14c10d8f", "fjp-worker-0"),
    ("c58a57b7e778a564", "fjp-worker-0"),
];

/// S5 的降级清单（单证据必须降级，多证据要 JFR + jstack 两臂才成立）。
const SINGLE_DOWNGRADE: [&str; 3] = ["c49b1fc2cd059c32", "f34f8af921cbb5ed", "f597b89352022a63"];

/// GD-P25 夹具 + 已建好的树（所有用例共用同一份口径）。
struct Fixture {
    spans: Vec<Span>,
    tree: TraceTree,
}

impl Fixture {
    fn gd_p25() -> Self {
        let document = read_json(&gd_p25_otlp());
        Self::from_document(&document)
    }

    fn from_document(document: &serde_json::Value) -> Self {
        let spans = otlp_spans(document);
        let tree = TraceTree::build(&TreeInput::new(&spans));
        Self { spans, tree }
    }

    fn gd_p20() -> Self {
        Self::from_document(&read_json(&gd_p20_otlp()))
    }

    /// 五维关联（本文件只喂 OTLP + jstack 两源，其余三类留空并断言其计数为 0）。
    fn links(&self, threads: &[jpa_domain::thread::Thread]) -> JvmLinkReport {
        JvmLinkReport::build(&JvmLinkInput {
            spans: &self.spans,
            tree: &self.tree,
            threads,
            lock_events: &[],
            samples: &[],
            gc_events: &[],
            window_slack_ns: 0,
            budget: &PathBudget::CONSERVATIVE,
        })
    }
}

// --------------------------------------------------------------------------------
// 结构面（S1 / C5 的分母）
// --------------------------------------------------------------------------------

#[test]
fn structure_face_matches_the_golden_counts() {
    let fixture = Fixture::gd_p25();
    assert_eq!(fixture.tree.span_total, SPAN_TOTAL);
    assert_eq!(fixture.tree.root_count, ROOT_COUNT);
    assert_eq!(fixture.tree.non_root_count(), NON_ROOT_COUNT);
    assert_eq!(fixture.tree.attached_edges, ATTACHED_EDGES);
    assert_eq!(fixture.tree.dangling_parent_count, DANGLING_PARENTS);
    // 「可直连 + 悬空 == 非根」是 golden 的 closed_form_S1，缺一条就是分母被偷换。
    assert_eq!(
        fixture.tree.attached_edges + fixture.tree.dangling_parent_count,
        fixture.tree.non_root_count()
    );
    assert_eq!(
        fixture.tree.unindexed_count, 0,
        "180 条都有身份，不该有游离计数"
    );
    assert_eq!(fixture.tree.too_deep_count, 0);
    assert_eq!(fixture.tree.completeness, TraceCompleteness::Partial);
    assert!(fixture.tree.completeness_is_honest());
}

#[test]
fn orphan_parent_pairs_are_itemised_verbatim() {
    let fixture = Fixture::gd_p25();
    let expected: Vec<(String, String)> = ORPHAN_PAIRS
        .iter()
        .map(|(span, parent)| (span.to_string(), parent.to_string()))
        .collect();
    assert_eq!(
        fixture.tree.orphan_pairs, expected,
        "六对悬空父子必须逐对同值，不能只对上条数"
    );
    assert!(fixture.tree.orphans_are_itemised());
}

#[test]
fn c5_missing_parents_are_neither_filled_nor_roots() {
    let fixture = Fixture::gd_p25();
    assert_eq!(fixture.tree.filled_parent_count, C5_FILLED);
    assert_eq!(fixture.tree.synthesized_root_count, C5_SYNTHESIZED);
    assert_eq!(fixture.tree.dangling_parent_count, DANGLING_PARENTS);
    assert!(fixture.tree.fabrication_is_absent());
    assert!(
        !jpa_analysis_trace::tree::may_backfill_a_missing_span(),
        "补齐缺失父的代码路径必须根本不存在"
    );
    assert!(!jpa_analysis_trace::tree::may_synthesize_a_root());
    // 真值侧故意丢弃的父 Span id 一个都不许出现在夹具里（出现即说明被「补齐」了）。
    let dropped = dropped_span_ids(&read_json(&groundtruth()));
    assert_eq!(dropped.len(), 6, "groundtruth 声明了 6 条被丢弃的父");
    let present: Vec<&String> = fixture
        .spans
        .iter()
        .filter_map(|span| span.identity.as_ref().map(|identity| &identity.span_id_raw))
        .filter(|raw| dropped.contains(raw))
        .collect();
    assert!(present.is_empty(), "被丢弃的父不得被补齐：{present:?}");
}

// --------------------------------------------------------------------------------
// C1：已观测 / 推断 / 未关联三分区
// --------------------------------------------------------------------------------

#[test]
fn c1_partitions_match_the_golden_buckets() {
    let fixture = Fixture::gd_p25();
    let threads = jstack_threads_both();
    let report = fixture.links(&threads);
    assert_eq!(report.thread.observed, C1_OBSERVED);
    assert_eq!(
        report.thread.observed_unverified, C1_OBSERVED_UNVERIFIED,
        "有名字但两份快照都没抓到，仍是观测——只是不可核对"
    );
    assert_eq!(report.thread.inferred, C1_INFERRED);
    assert_eq!(report.thread.unlinked, C1_UNLINKED);
    assert_eq!(report.thread.conflicts, IDENTITY_CONFLICTS);
    assert_eq!(report.name_attr_missing, NAME_ATTR_MISSING);
    assert_eq!(
        report.name_empty, NAME_EMPTY,
        "空串是虚拟线程匿名命名，与缺失分开记"
    );
    assert_eq!(report.asserted_absent, 0, "快照没抓到 ≠ 线程不存在");
    assert_eq!(report.rows_of(LinkDimension::Thread), C1_ROWS);
    assert!(report.thread.partition_is_closed(C1_ROWS));
    assert!(report.passes_c1());
    assert!(report
        .rows
        .iter()
        .all(|row| row.carries_the_triple() && row.inferred_carries_counter_evidence()));
}

#[test]
fn c1_inferred_rows_are_exactly_the_golden_six() {
    let fixture = Fixture::gd_p25();
    let threads = jstack_threads_both();
    let report = fixture.links(&threads);
    let inferred: Vec<(&str, &str)> = report
        .rows
        .iter()
        .filter(|row| row.label == LABEL_THREAD_ID_INFERRED)
        .map(|row| {
            (
                row.span_raw.as_str(),
                row.evidence.metadata.target_entity.entity_id.as_str(),
            )
        })
        .collect();
    let mut got = inferred.clone();
    got.sort_unstable();
    let mut want: Vec<(&str, &str)> = TID_INFERRED.to_vec();
    want.sort_unstable();
    assert_eq!(
        got, want,
        "推断侧成员必须逐条同值（⇒ D-99 的教训：行级清单要有来源）"
    );
    // 六条全落在同一个池线程上、分属六条 trace ⇒ 复用上限与反证都不得缺席。
    for row in report
        .rows
        .iter()
        .filter(|row| row.label == LABEL_THREAD_ID_INFERRED)
    {
        assert!(
            row.evidence.ceiling <= PoolReuseConstraint::CEILING,
            "tid 反查的置信上限不许越过池复用约束：{}",
            row.span_raw
        );
        assert!(row.evidence.counter_evidence_is_stated());
        assert!(!row.observed, "反查得来的归属属于推断侧");
        assert!(row.basis.contains("tid=") || row.basis.contains("反查"));
    }
}

#[test]
fn the_unverified_split_keeps_91_and_59_apart() {
    let fixture = Fixture::gd_p25();
    let threads = jstack_threads_both();
    let report = fixture.links(&threads);
    // golden 的 S2_missed_breakdown：91（命中快照）+ 6（tid 反查）+ 59（未覆盖）+ 24（空名）= 180。
    let rows_with = |label: &str| {
        report
            .rows
            .iter()
            .filter(|row| row.dimension == LinkDimension::Thread && row.label == label)
            .count()
    };
    let covered = rows_with(LABEL_THREAD_NAME);
    let unverified = rows_with(LABEL_THREAD_NAME_UNVERIFIED);
    assert_eq!(covered, 91);
    assert_eq!(unverified, C1_OBSERVED_UNVERIFIED);
    assert_eq!(
        covered + unverified + C1_INFERRED + C1_UNLINKED + NAME_EMPTY,
        SPAN_TOTAL
    );
}

#[test]
fn method_dimension_and_instrument_events_match_the_golden() {
    let fixture = Fixture::gd_p25();
    let threads = jstack_threads_both();
    let report = fixture.links(&threads);
    assert_eq!(report.rows_of(LinkDimension::Method), METHOD_SPANS);
    assert_eq!(report.events_legal, EVENTS_LEGAL);
    assert_eq!(report.spans_with_events, SPANS_WITH_EVENTS);
    assert_eq!(report.events_total, EVENTS_LEGAL, "本夹具没有不合法事件");
    // 只有 OTLP 单源时锁维度一律降级：多证据要 JFR + jstack 两臂，缺臂就不许凑。
    // `total()` 是三类的互斥全覆盖，先钉分母再钉分布。
    assert_eq!(report.lock_evidence.total(), LOCK_CLAIMING_SPANS);
    assert_eq!(report.lock_evidence.multi, 0, "没有第二源就不该有多证据");
    assert_eq!(report.lock_evidence.single_downgrade, LOCK_CLAIMING_SPANS);
    assert_eq!(report.lock_evidence.none, 0);
    // golden 标为单证据降级的三条必须真的落在降级行里（而不是只对上总数）。
    let lock_rows: Vec<&str> = report
        .rows
        .iter()
        .filter(|row| row.dimension == LinkDimension::Lock)
        .map(|row| row.span_raw.as_str())
        .collect();
    for span in SINGLE_DOWNGRADE {
        assert!(lock_rows.contains(&span), "{span} 必须出现在锁维度行里");
    }
    assert_eq!(
        report
            .rows
            .iter()
            .filter(|row| row.label == LABEL_LOCK_MULTI)
            .count(),
        0,
        "零多证据行才跟 `lock_evidence.multi == 0` 一致"
    );
    assert_eq!(
        report
            .rows
            .iter()
            .filter(|row| row.label == LABEL_LOCK_SINGLE)
            .count(),
        LOCK_CLAIMING_SPANS
    );
    assert!(report.single_evidence_is_capped());
    assert_eq!(
        report.profile.total(),
        0,
        "未喂 JFR 采样，Profile 维度必须空"
    );
    assert_eq!(report.gc.total(), 0, "未喂 GC 事件，GC 维度必须空");
    assert!(report.links_are_complete_for(LinkDimension::Thread));
    assert!(report.links_are_complete_for(LinkDimension::Method));
    assert!(report.no_causal_claim() && report.causal_claims == 0);
    assert!(report.text_is_clean());
}

// --------------------------------------------------------------------------------
// C2：重叠确实存在，但一条边也不许多造
// --------------------------------------------------------------------------------

#[test]
fn c2_overlap_is_counted_but_never_becomes_an_edge() {
    let fixture = Fixture::gd_p25();
    let report = CriticalPathReport::build(&CriticalPathInput {
        spans: &fixture.spans,
        tree: &fixture.tree,
        focus: Some("housekeeping"),
        budget: &PathBudget::CONSERVATIVE,
    });
    assert_eq!(report.overlap.pairs, C2_OVERLAP_PAIRS);
    assert_eq!(report.overlap.cross_trace, C2_CROSS_TRACE);
    assert_eq!(report.overlap.same_trace, 0);
    assert_eq!(report.edges_from_overlap, C2_EDGES);
    assert!(
        !report.overlap.truncated,
        "242 对远低于预算上界，不该出现截断"
    );
    assert!(report.overlap_never_became_an_edge());
    assert!(
        !jpa_analysis_trace::critical_path::overlap_may_create_an_edge(),
        "代码路径本身 must 不可达"
    );
    // 同一批重叠对喂给逻辑调用：由重叠派生的关系必须 0 条。
    let calls = LogicalCallReport::build(&LogicalCallInput {
        spans: &fixture.spans,
        tree: &fixture.tree,
        overlap_pairs: report.overlap.pairs,
    });
    assert_eq!(calls.overlap_pairs, C2_OVERLAP_PAIRS);
    assert_eq!(calls.overlap_derived_relations, 0);
    assert!(calls.overlap_never_became_a_call());
    assert!(calls.all_carry_the_triple());
    assert!(calls.cross_thread_relations_carry_counter_evidence());
    assert!(calls.is_well_formed());
}

// --------------------------------------------------------------------------------
// C3 / C4：池复用与异步链
// --------------------------------------------------------------------------------

#[test]
fn c3_pool_reuse_yields_no_cross_request_misattribution() {
    let fixture = Fixture::gd_p25();
    let cases: Vec<PoolReuseCase> = pool_reuse_cases(&read_json(&groundtruth()))
        .into_iter()
        .map(|case| PoolReuseCase {
            key: case.key,
            worker: case.worker,
            trace_a: case.trace_a,
            trace_b: case.trace_b,
        })
        .collect();
    assert_eq!(cases.len(), C3_SAMPLE_GROUPS);
    let report = AsyncContextReport::build(&AsyncInput {
        spans: &fixture.spans,
        tree: &fixture.tree,
        threads: &jstack_threads_both(),
        cases: &cases,
    });
    assert_eq!(report.sample_groups, C3_SAMPLE_GROUPS);
    assert_eq!(report.same_worker_span_pairs, C3_SAME_WORKER_PAIRS);
    assert_eq!(report.cross_request_misattribution_count(), 0);
    assert!(report.passes_c3());
    assert!(
        !jpa_analysis_trace::async_context::thread_identity_proves_request_context(),
        "「同一线程 = 同一请求」这条推理必须根本不存在"
    );
    assert!(report.attribution_ignores_worker_identity());
    assert!(report.counter_evidence_is_attached());
    assert!(
        report.queue_wait_is_absent(),
        "缺提交时刻就只能报不可算，不得造数"
    );
}

#[test]
fn c4_async_chains_partition_without_losing_the_gaps() {
    let fixture = Fixture::gd_p25();
    let cases: Vec<PoolReuseCase> = pool_reuse_cases(&read_json(&groundtruth()))
        .into_iter()
        .map(|case| PoolReuseCase {
            key: case.key,
            worker: case.worker,
            trace_a: case.trace_a,
            trace_b: case.trace_b,
        })
        .collect();
    let report = AsyncContextReport::build(&AsyncInput {
        spans: &fixture.spans,
        tree: &fixture.tree,
        threads: &jstack_threads_both(),
        cases: &cases,
    });
    assert_eq!(report.async_span_count, C4_ASYNC_SPANS);
    assert_eq!(report.traceable_to_root, C4_TRACEABLE);
    assert_eq!(report.broken_chain, C4_BROKEN);
    assert_eq!(report.too_deep, 0, "180 条里没有 64 跳以上的父链");
    assert_eq!(
        report.traceable_to_root + report.broken_chain + report.too_deep,
        report.async_span_count,
        "可上溯 + 断链 + 超限必须覆盖全部异步 Span，缺口不许藏进分母"
    );
    assert!(report.passes_c4());
    // 断链的 6 条正是 C5 那 6 条悬空父的下游，两处口径必须同源。
    assert_eq!(report.broken_chain, fixture.tree.dangling_parent_count);
}

// --------------------------------------------------------------------------------
// jstack 侧（跨域的第二源）
// --------------------------------------------------------------------------------

#[test]
fn jstack_snapshot_face_matches_the_golden() {
    let first = read_text(&jstack_snapshot(1));
    let second = read_text(&jstack_snapshot(2));
    let jvm = jpa_kernel::JvmInstanceId::new();
    // golden 的 `threads:` 是**线程头**口径，不要求带 `#N`。
    assert_eq!(jstack_header_names(&first).len(), JSTACK_L1_THREADS);
    assert_eq!(jstack_header_names(&second).len(), JSTACK_L2_THREADS);
    // 关联索引只取带 `#javaThreadId` 的那批：两边数量不同是口径差异，不是谁读错了。
    assert_eq!(jstack_threads(&first, &jvm).len(), JSTACK_L1_INDEXABLE);
    assert_eq!(jstack_threads(&second, &jvm).len(), JSTACK_L2_INDEXABLE);
    assert_eq!(jstack_indexable_names(&first).len(), JSTACK_L1_INDEXABLE);
    // 被排除的必须是 JVM 内部线程，且没有一个名字出现在 OTLP 属性侧——否则「不进
    // 索引」会把本可核对的 Span 洗成「快照未覆盖」，59 就是假的。
    let indexable: std::collections::BTreeSet<String> =
        jstack_indexable_names(&first).into_iter().collect();
    let excluded: Vec<String> = jstack_header_names(&first)
        .into_iter()
        .filter(|name| !indexable.contains(name))
        .collect();
    assert_eq!(excluded.len(), JSTACK_L1_THREADS - JSTACK_L1_INDEXABLE);
    assert!(
        excluded.iter().all(|name| {
            name.starts_with("GC Thread")
                || name.starts_with("G1 ")
                || name.starts_with("VM ")
                || name.starts_with("Reference")
                || name.starts_with("Finalizer")
                || name.starts_with("Signal")
        }),
        "排除集里出现了非 JVM 内部线程，说明索引口径在漏真实工作线程：{excluded:?}"
    );
    let fixture = Fixture::gd_p25();
    let claimed: Vec<&str> = fixture
        .spans
        .iter()
        .flat_map(|span| span.span_attributes.iter())
        .filter(|(key, _)| key == "jpa.thread" || key == "thread.name")
        .map(|(_, value)| value.as_str())
        .collect();
    for name in &excluded {
        assert!(
            !claimed.contains(&name.as_str()),
            "无 `#N` 的线程名 {name} 却出现在 OTLP 属性侧，必须进索引"
        );
    }
    // ownable：段存在数与持有条目数是两个量（golden `ownable_sections` vs `nonempty`）。
    assert_eq!(ownable_section_count(&first), JSTACK_L1_OWNABLE_SECTIONS);
    assert_eq!(ownable_section_count(&second), JSTACK_L2_OWNABLE_SECTIONS);
    assert_eq!(
        ownable_entries(&first) + ownable_entries(&second),
        JSTACK_OWNABLE_ENTRIES,
        "golden 的 S5 关键数 `jstack_ownable_entries == 2`"
    );
    // `jcmd Thread.print` 根本没这个段（R-31）：读不到 ≠ 没有持有。
    let jcmd_sections = ownable_section_count(&read_text(&jcmd_snapshot(1)))
        + ownable_section_count(&read_text(&jcmd_snapshot(2)));
    assert_eq!(
        jcmd_sections, 0,
        "同一批快照：jstack -l 有 67 个 ownable 段而 jcmd 有 0 个 ⇒ 来源能力差异"
    );
}

// --------------------------------------------------------------------------------
// GD-P20：合成件回归（hex id + 官方语义约定名 + ghost-thread）
// --------------------------------------------------------------------------------

#[test]
fn gd_p20_ghost_thread_stays_unlinked() {
    let fixture = Fixture::gd_p20();
    assert_eq!(fixture.tree.span_total, 8);
    assert_eq!(fixture.tree.root_count, 2);
    assert_eq!(fixture.tree.dangling_parent_count, 1);
    assert_eq!(
        fixture.tree.orphan_pairs,
        vec![(
            "a1b2c3d4e5f60005".to_string(),
            "ffffffffffffffff".to_string()
        )],
        "真件 GD-P25 的 6 条不许把合成件的 1 条带崩"
    );
    // 空快照 = 「任何来源都不存在」的同窗复现：只有无键那条能进 unlinked。
    let report = fixture.links(&[]);
    assert_eq!(report.thread.unlinked, 1, "ghost-thread 必须保持 unlinked");
    assert_eq!(report.name_attr_missing, 1);
    assert_eq!(
        report.thread.inferred, 0,
        "没有 tid 可反查，一条也不许推断出来"
    );
    assert_eq!(report.thread.observed, 7);
    assert_eq!(report.thread.observed_unverified, 7);
    assert_eq!(report.rows_of(LinkDimension::Thread), 8);
    assert_eq!(
        report
            .rows
            .iter()
            .filter(|row| row.label == NO_LINK)
            .count(),
        1
    );
    // C1 本身的「观测与推断同时非空」不适用于本件：这里没有 tid 可反查，inferred 恒 0。
    // 适用于本件的是分区闭合 + 三元组齐备 + unlinked 真留在表里 + 不拿「没抓到」当「不存在」。
    assert!(report
        .thread
        .partition_is_closed(report.rows_of(LinkDimension::Thread)));
    assert!(report.rows.iter().all(|row| row.carries_the_triple()));
    assert!(report.unlinked_is_retained());
    assert!(report.absence_is_not_nonexistence());
    assert!(report.no_causal_claim() && report.causal_claims == 0);
}

#[test]
fn gd_p25_ids_are_base64_not_hex() {
    // 「hex 优先」这条读取顺序能安全成立的前提：GD-P25 里没有一条 id 长得像 hex。
    let document = read_json(&gd_p25_otlp());
    let mut suspicious = 0usize;
    for rs in document["resourceSpans"].as_array().unwrap() {
        for ss in rs["scopeSpans"].as_array().unwrap() {
            for raw in ss["spans"].as_array().unwrap() {
                for key in ["traceId", "spanId"] {
                    let value = raw[key].as_str().unwrap_or_default();
                    if value.len() == key.len() * 2 && value.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        suspicious += 1;
                    }
                }
            }
        }
    }
    assert_eq!(
        suspicious, 0,
        "出现歧义 id 时读取顺序会改变结果，必须显式处理"
    );
}

/// 夹具属性的分组计数（只为把上面的字面量对齐到**同一份**夹具，不参与判定）。
#[allow(dead_code)]
fn attribute_histogram(spans: &[Span]) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for span in spans {
        for (key, _) in &span.span_attributes {
            *out.entry(key.clone()).or_insert(0) += 1;
        }
    }
    out
}
