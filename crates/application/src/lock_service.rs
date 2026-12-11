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
        })?;
        let observed_at = bundle.snapshots.last().map_or_else(
            || document_anchor(0),
            |snapshot| snapshot.observed_at.clone(),
        );
        let top = options.top.max(1);

        // 跨快照重复等待关系：只有两份以上快照才给得出，且间隔必须能算（否则不建）。
        let repeats = repeated_observations(&bundle);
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
            notes.push(
                "只有单次快照：任何等待时长都给不出（精确值、下界、估算、依实现四类皆无），\
                 本段只输出「谁在等哪把锁、谁持有」的瞬时关系。"
                    .to_string(),
            );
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

/// 把两份快照里「同一条 (锁, 等待者) 的等待关系」配成重复观测。
///
/// 间隔取不到（时间行缺失、两份快照同秒、或只有一份快照）时**不产出**重复项：
/// 没有间隔就没有下界，硬给一个数会把 §9.1 的第 3 行读成第 1 行。
fn repeated_observations(bundle: &DumpBundle) -> Vec<contention::RepeatObservation> {
    if bundle.snapshots.len() < 2 {
        return Vec::new();
    }
    let (earlier, later) = (bundle.snapshots.len() - 2, bundle.snapshots.len() - 1);
    let (Some(first), Some(second)) = (
        bundle.snapshot_naive_ns[earlier],
        bundle.snapshot_naive_ns[later],
    ) else {
        return Vec::new();
    };
    let delta = second.saturating_sub(first);
    if delta <= 0 {
        return Vec::new();
    }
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
