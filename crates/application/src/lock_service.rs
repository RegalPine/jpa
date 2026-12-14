//! 锁分析用例（P6 计划 §Stage 6.2，WP-P6-004~006 出口）。
//!
//! 与 [`crate::thread_service`] 共用同一份 [`DumpBundle`]：`jpa thread deadlock` 与
//! `jpa lock graph` 必须看到**同一张等待图**，各建一次图就会出现「同一份数据两个
//! 等待边数」的分裂（JPA-04-007 §10.3 的完备度分档也随之分裂）。
//!
//! # 三条硬纪律（每条都有产品字段承接，不是注释）
//!
//! 1. **四口径不合并**（JPA-04-007 §9.1）：`EXACT` / `LOWER_BOUND` /
//!    `SAMPLED_ESTIMATE` / `IMPLEMENTATION_DEFINED` 性质不同，求和等于造一个没有
//!    口径的数。本层只出 [`LockContentionSummary::totals_by_caliber`] 的分组表，
//!    并且 `publishable_total` 只在**恰好命中单一口径**时给值。
//! 2. **单次快照不断言持续竞争**：没有第二次观测就没有重复等待关系，
//!    [`ContentionReport::snapshot_only`] 为 `true` 时本层把 `sustained` 一律判否。
//! 3. **持有者未知的锁不参与竞争结论**：`- waiting to lock` 而拿不到 owner（未加
//!    `-l` 的 dump 常见）只进「待补证据」桶（[`LockView::is_contended_without_owner`]）。

use std::path::PathBuf;

use jpa_analysis_lock::{contention, graph};
use jpa_kernel::{Duration, ExitCode, JpaError};

use crate::service::ApplicationService;
use crate::thread_service::{
    completeness_label, disclaimers, document_anchor, entity_lock_id, entity_thread_id,
    grade_label, DumpBundle, ThreadAnalyzeOptions,
};

// C10 / D-338：报告 DTO 已迁出为 `jpa-report`（本层只做取数与组装），
// 这里保留既有路径以免入口与测试的 import 被动漂移。
pub use jpa_report::model::lock::{
    CaliberRow, HotspotRow, LockAnalysisReport, LockContentionSummary, LockGraphSummary,
    LockViewRow,
};

/// 锁分析的入口旋钮。
#[derive(Debug, Clone, Default)]
pub struct LockAnalyzeOptions {
    /// 主 Thread Dump（或已归一的锁事件来源）路径
    pub file: PathBuf,
    /// 第二份快照；给出后可把重复等待推成下界（JPA-04-007 §9.1 第 3 行）
    pub second_file: Option<PathBuf>,
    /// 热点榜 Top-N
    pub top: usize,
}

/// 锁用例入口。
#[derive(Debug, Default)]
pub struct LockService {
    _priv: (),
}

impl LockService {
    /// 从 [`ApplicationService`] 构造。
    pub fn from_service(_service: &ApplicationService) -> Result<Self, JpaError> {
        Ok(Self { _priv: () })
    }

    /// 出竞争与锁图两段。
    pub fn analyze(&self, options: &LockAnalyzeOptions) -> Result<LockAnalysisReport, JpaError> {
        let bundle = DumpBundle::load(&ThreadAnalyzeOptions {
            file: options.file.clone(),
            second_file: options.second_file.clone(),
            // 锁侧不报池分组，因此不扩展命名模式表
            extra_pool_prefix: Vec::new(),
        })?;
        let observed_at = bundle.snapshots.last().map_or_else(
            || document_anchor(0),
            |snapshot| snapshot.observed_at.clone(),
        );
        let top = options.top.max(1);

        // 跨快照重复等待关系：只有两份以上快照才给得出，且间隔必须能算（否则不建）。
        let repeats = repeated_observations(&bundle);
        // 成因与配套事实必须在同一个 bundle 上判定：`snapshot_only` 光看 repeats，
        // 会把「两份同秒采集」说成「只有单次快照」（T-6a）。
        let snapshot_only_basis = classify_snapshot_only_basis(&bundle, &repeats);
        let cross_interval_ms = cross_snapshot_interval(&bundle).map(|ns| ns / 1_000_000);
        let repeat_pairs = cross_snapshot_repeat_pairs(&bundle);
        let report = contention::correlate(&contention::ContentionInput {
            events: &bundle.events,
            observed_at: &observed_at,
            repeats: &repeats,
            sampling_interval: None,
        });
        let totals = report
            .totals_by_caliber()
            .into_iter()
            .map(|total| CaliberRow {
                caliber: format!("{:?}", total.caliber),
                records: total.records,
                sum_ns: total.sum_ns,
                all_are_lower_bounds: total.all_are_lower_bounds,
            })
            .collect();
        let publishable = report.publishable_total();
        let hotspots = report
            .hotspots(top)
            .iter()
            .map(|item| HotspotRow {
                lock: item.lock_id.to_string(),
                contention_count: item.contention_count,
                distinct_waiters: item.distinct_waiters,
                owner_is_known: item.owner_is_known,
                calibers: item
                    .calibers
                    .iter()
                    .map(|caliber| format!("{caliber:?}"))
                    .collect(),
                lower_bound_ns: item.lower_bound_ns,
                // 形态标签取 `ContentionType::label()` 而不是 `{:?}`：Debug 形
                // (`ConditionWait`) 与 §13.5 的规范词 (`CONDITION_WAIT`) 不同形，
                // 拼调试格式会把报告里的词表与库里的词表分成两套。
                wait_forms: item
                    .contention_types
                    .iter()
                    .map(|(kind, count)| (kind.label().to_string(), *count))
                    .collect(),
                acquisition_blocking_is_observed: item.acquisition_blocking_is_observed(),
            })
            .collect();
        let sustained = !report.snapshot_only
            && report
                .aggregatable()
                .iter()
                .any(|record| report.sustained_contention_is_assertable(record.lock_id));
        // 去重后的等待关系数：`records` 按事件计，跨快照的同一关系会重复计入。
        let distinct_relations = report
            .aggregatable()
            .iter()
            .map(|record| (record.lock_id, record.waiter_thread_id))
            .collect::<std::collections::BTreeSet<_>>()
            .len();

        let projection = graph::project(&bundle.built.graph);
        let views = projection
            .views()
            .iter()
            .map(|view| LockViewRow {
                lock: view.lock_key.clone(),
                waiters: view.waiters.clone(),
                holders: view.holders.clone(),
                relation_count: view.relations.len(),
                owner_is_unknown: view.owner_is_unknown,
                has_cycle_admissible_edge: view.has_cycle_admissible_edge,
            })
            .collect();
        let mut notes = Vec::new();
        if report.aggregatable().len() > distinct_relations {
            notes.push(format!(
                "分口径合计按**等待事件**计数：同一等待关系在 k 份快照里都被观测到会贡献 k 条下界，\
                 因此合计是「逐条记录的下界之和」而不是「去重后的等待关系总时长」。\
                 本次进入统计 {} 条记录、对应 {} 个不同关系。",
                report.aggregatable().len(),
                distinct_relations,
            ));
        }
        if report.snapshot_only {
            // 成因分三种，说错一种就是把现场抹掉（T-6a）：过去不分成因，
            // 两份同秒采集的现场被统一披露成「只有单次快照」，与同输出的
            // `snapshot_count = 2` 自相矛盾。
            let note = match snapshot_only_basis.as_deref() {
                Some("NO_CROSS_SNAPSHOT_INTERVAL") => format!(
                    "采到 {} 份快照，但相邻两份的时间戳定不出间隔（同秒采集或时间行缺失）：\
                     下界时长依赖间隔，间隔取不到即四类时长皆无（精确值、下界、估算、依实现）。\
                     跨快照可对齐的等待关系 {} 条——这支撑「同一条等待关系在两次采集里都存在」\
                     的**定性**说法，支撑不了任何纳秒数字。本段只输出「谁在等哪把锁、谁持有」\
                     的瞬时关系。",
                    bundle.snapshot_count, repeat_pairs,
                ),
                Some("NO_REPEATED_WAIT") => format!(
                    "快照间隔可定（{} ms），但跨快照没有重复出现的等待关系：\
                     下界口径无对象可套，本段只输出「谁在等哪把锁、谁持有」的瞬时关系。",
                    cross_interval_ms.unwrap_or_default(),
                ),
                _ => "只有单次快照：任何等待时长都给不出（精确值、下界、估算、依实现四类皆无），\
                      本段只输出「谁在等哪把锁、谁持有」的瞬时关系。"
                    .to_string(),
            };
            notes.push(note);
        }
        if bundle.ledger.ownable_is_gap {
            notes.push(
                "缺 `Locked ownable synchronizers:` 段（不是段内为 0）：AQS 侧持有关系读 ABSENT，\
                 竞争与死锁等级封顶。"
                    .to_string(),
            );
        }
        let partial = projection.completeness()
            != jpa_domain::lock::CollectionCompleteness::Complete
            || report.snapshot_only;

        Ok(LockAnalysisReport {
            source_file: bundle.file_label.clone(),
            snapshot_count: bundle.snapshot_count,
            event_count: bundle.events.len(),
            event_sources: bundle.ledger.source_counts.clone(),
            contention: LockContentionSummary {
                records: report.records.len(),
                aggregatable: report.aggregatable().len(),
                rejected_without_evidence: report.rejected_without_evidence,
                uncalibrated: report.uncalibrated,
                open_waits: report.open_waits,
                snapshot_only: report.snapshot_only,
                snapshot_only_basis: snapshot_only_basis.clone(),
                cross_snapshot_interval_ms: cross_interval_ms,
                cross_snapshot_repeat_pairs: repeat_pairs,
                totals_by_caliber: totals,
                publishable_total_ns: publishable.as_ref().and_then(|total| total.sum_ns),
                publishable_caliber: publishable.map(|total| format!("{:?}", total.caliber)),
                hotspots,
                sustained_is_assertable: sustained,
                distinct_relations_in_stats: distinct_relations,
            },
            graph: LockGraphSummary {
                edge_count: projection.graph().edges.len(),
                projected_edge_count: projection.projected_edge_count(),
                resolved_edge_count: projection
                    .graph()
                    .edges
                    .len()
                    .saturating_sub(bundle.built.dangling_edge_count as usize),
                covers_every_edge: projection.covers_every_edge(),
                declared_without_edges: projection.declared_without_edges(),
                lock_count: bundle.locks.len(),
                dangling_edge_count: bundle.built.dangling_edge_count,
                holder_conflict_count: bundle.built.holder_conflict_count,
                unresolvable_thread_count: bundle.built.unresolvable_thread_count,
                graph_completeness: completeness_label(projection.completeness()),
                grade_ceiling: grade_label(projection.deadlock_grade_ceiling()),
                traversal_budget_is_valid: projection.traversal_budget_is_valid(),
                contended_without_owner: projection
                    .views()
                    .iter()
                    .filter(|view| view.is_contended_without_owner())
                    .count(),
                contended_with_known_owner: projection
                    .views()
                    .iter()
                    .filter(|view| view.is_contended_with_known_owner())
                    .count(),
                holder_is_also_waiting: projection
                    .views()
                    .iter()
                    .filter(|view| view.holder_is_also_waiting())
                    .count(),
                views,
            },
            disclaimers: disclaimers().into_iter().map(str::to_string).collect(),
            partial,
            notes,
            exit_code: if partial {
                ExitCode::PartialSuccess
            } else {
                ExitCode::Success
            },
        })
    }
}

/// 相邻两份快照之间的可定时间隔（纳秒）。
///
/// 取不到即 `None`：只有一份快照、时间行缺失、或两份同秒（真实现场就是这样——
/// 四份 `kill -3` 的时间戳同一秒）。**同秒必须是同秒的样子**，不能因为
/// 「有两份快照」就当成间隔已知。
fn cross_snapshot_interval(bundle: &DumpBundle) -> Option<i64> {
    if bundle.snapshots.len() < 2 {
        return None;
    }
    let (earlier, later) = (bundle.snapshots.len() - 2, bundle.snapshots.len() - 1);
    let (Some(first), Some(second)) = (
        bundle.snapshot_naive_ns[earlier],
        bundle.snapshot_naive_ns[later],
    ) else {
        return None;
    };
    let delta = second.saturating_sub(first);
    (delta > 0).then_some(delta)
}

/// 跨快照重复出现的等待关系条数（**与间隔能否定出无关**）。
///
/// 「同一 (锁, 等待者) 在两次采集里都堵着」是一个不依赖计时的事实，它能支撑
/// 「这条等待关系持续存在」的定性说法，但支撑不了任何纳秒数字。
fn cross_snapshot_repeat_pairs(bundle: &DumpBundle) -> usize {
    if bundle.snapshots.len() < 2 {
        return 0;
    }
    let (earlier, later) = (bundle.snapshots.len() - 2, bundle.snapshots.len() - 1);
    match (bundle.wait_pairs.get(earlier), bundle.wait_pairs.get(later)) {
        (Some(a), Some(b)) => a.intersection(b).count(),
        _ => 0,
    }
}

/// `snapshot_only` 的成因（不靠文案猜）。
///
/// 这是 **T-6a** 的落点：`contention::correlate` 只能看 `repeats` 是否为空，
/// 无从知道现场到底有几份快照，于是「两份同秒采集」被披露成「只有单次快照」——
/// 同一份输出里 `lifecycle.single_snapshot = false` 与 `snapshot_count = 2`
/// 直接跟这句话打架。成因判定需要 bundle，因此只能在服务层做。
fn classify_snapshot_only_basis(
    bundle: &DumpBundle,
    repeats: &[contention::RepeatObservation],
) -> Option<String> {
    if !repeats.is_empty() {
        return None;
    }
    Some(
        if bundle.snapshots.len() < 2 {
            "SINGLE_SNAPSHOT"
        } else if cross_snapshot_interval(bundle).is_none() {
            "NO_CROSS_SNAPSHOT_INTERVAL"
        } else {
            "NO_REPEATED_WAIT"
        }
        .to_string(),
    )
}

/// 把两份快照里「同一条 (锁, 等待者) 的等待关系」配成重复观测。
///
/// 间隔取不到（时间行缺失、两份快照同秒、或只有一份快照）时**不产出**重复项：
/// 没有间隔就没有下界，硬给一个数会把 §9.1 的第 3 行读成第 1 行。
fn repeated_observations(bundle: &DumpBundle) -> Vec<contention::RepeatObservation> {
    let Some(delta) = cross_snapshot_interval(bundle) else {
        return Vec::new();
    };
    let (earlier, later) = (bundle.snapshots.len() - 2, bundle.snapshots.len() - 1);
    let interval = Duration::from_nanos(delta);
    bundle.wait_pairs[earlier]
        .intersection(&bundle.wait_pairs[later])
        .map(|(name, address)| contention::RepeatObservation {
            lock_id: entity_lock_id(address),
            waiter: entity_thread_id(name),
            interval,
        })
        .collect()
}
