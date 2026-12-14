//! `lock` 域的报告 DTO（C10 / **D-338** 自 `application/src/lock_service.rs` 迁出）。
//!
//! 这里只放**数据形状**：判定与取数仍住 application 的 service，本层不做
//! 计算，也不补数据——计划 §Stage 8 写明「纯渲染迁移」。
//! application 侧以 `pub use jpa_report::model::lock::{…}` 保留既有路径。

use jpa_kernel::ExitCode;

/// 单把锁的热点行。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct HotspotRow {
    pub lock: String,
    pub contention_count: usize,
    pub distinct_waiters: usize,
    pub owner_is_known: bool,
    pub calibers: Vec<String>,
    pub lower_bound_ns: Option<u64>,
    /// 等待形态分布（§13.5 规范标签 + 条数，按条数降序、同数按 `ContentionType::ALL` 定序）。
    ///
    /// 本行的排序键是「观测到的竞争条数」，而条数不区分监视器获取阻塞与条件等待。
    /// 空向量只意味着没有形态记录，不等价于「全是强争用」。
    pub wait_forms: Vec<(String, usize)>,
    /// 本锁是否至少观测到一条**获取阻塞**形态。
    ///
    /// `false` 时的「竞争条数」只能读成「这么多线程挂在这把锁相关的条件上」，
    /// 不能读成「锁竞争激烈」。判定在分析层（`LockHotspot`），本层只存结论。
    pub acquisition_blocking_is_observed: bool,
}

/// 一把锁在图上的投影行。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct LockViewRow {
    pub lock: String,
    pub waiters: Vec<String>,
    pub holders: Vec<String>,
    pub relation_count: usize,
    pub owner_is_unknown: bool,
    pub has_cycle_admissible_edge: bool,
}

/// 分口径合计行。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct CaliberRow {
    pub caliber: String,
    pub records: usize,
    pub sum_ns: Option<u64>,
    pub all_are_lower_bounds: bool,
}

/// 竞争段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct LockContentionSummary {
    pub records: usize,
    pub aggregatable: usize,
    pub rejected_without_evidence: usize,
    pub uncalibrated: usize,
    pub open_waits: usize,
    /// 单次快照口径下任何时长都给不出（此时本段只出「谁在等谁」）
    pub snapshot_only: bool,
    /// `snapshot_only` 的**成因码**（T-6a）。`snapshot_only = false` 时为 `None`。
    ///
    /// `SINGLE_SNAPSHOT` = 现场只有一份 dump；`NO_CROSS_SNAPSHOT_INTERVAL` = 有 ≥2 份
    /// 但时间戳算不出间隔（同秒 `kill -3` 常见）；`NO_REPEATED_WAIT` = 间隔能算但跨快照
    /// 没有重复的等待关系。三者给的证据强度完全不同，过去合成一句「只有单次快照」，
    /// 在同秒采集的现场里与同输出的 `snapshot_count` 直接矛盾。
    pub snapshot_only_basis: Option<String>,
    /// 跨快照间隔（毫秒）。`None` = 时间戳定不出间隔（此时下界口径不可用）。
    pub cross_snapshot_interval_ms: Option<i64>,
    /// 跨快照能对齐的等待关系数（未按间隔过滤，纯事实计数）。
    pub cross_snapshot_repeat_pairs: usize,
    pub totals_by_caliber: Vec<CaliberRow>,
    /// 可对外发布的总时长；跨口径时为 `None`（§9.1 末段）
    pub publishable_total_ns: Option<u64>,
    pub publishable_caliber: Option<String>,
    pub hotspots: Vec<HotspotRow>,
    /// 能否断言「持续竞争」（需要重复观测证据）
    pub sustained_is_assertable: bool,
    /// 进入统计的**不同等待关系**数（按 (锁, 等待者) 去重）。
    ///
    /// `records` 按**等待事件**计数：同一关系在 k 份快照里都被观测到就贡献 k 条，
    /// 每条各带一个「≥ 快照间隔」的下界。因此 `SNAPSHOT_INTERVAL_INFERRED`
    /// 的合计是「逐条记录的下界之和」，**不是**「去重后的等待关系总时长」。
    /// 两个数一起给出，读者就能看到重复计数的倍数（GD-S07 双臂实测 16 / 8）。
    pub distinct_relations_in_stats: usize,
}

/// 锁图段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct LockGraphSummary {
    pub edge_count: usize,
    pub projected_edge_count: usize,
    /// 持有者已知的边数（= `edge_count − dangling_edge_count`）。
    ///
    /// 单独给而不是让调用方做减法：golden 的 `wait_for_edge_count` 就是这一项，
    /// 「图上有几条边」与「其中几条真能指认阻塞者」是两个不同口径。
    pub resolved_edge_count: usize,
    pub covers_every_edge: bool,
    pub declared_without_edges: usize,
    pub lock_count: usize,
    pub dangling_edge_count: u64,
    pub holder_conflict_count: u64,
    pub unresolvable_thread_count: u64,
    pub graph_completeness: &'static str,
    pub grade_ceiling: &'static str,
    pub traversal_budget_is_valid: bool,
    pub contended_without_owner: usize,
    pub contended_with_known_owner: usize,
    pub holder_is_also_waiting: usize,
    pub views: Vec<LockViewRow>,
}

/// `jpa lock` 的完整产物。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct LockAnalysisReport {
    pub source_file: String,
    pub snapshot_count: usize,
    pub event_count: usize,
    pub event_sources: Vec<(String, usize)>,
    pub contention: LockContentionSummary,
    pub graph: LockGraphSummary,
    pub disclaimers: Vec<String>,
    pub partial: bool,
    pub notes: Vec<String>,
    pub exit_code: ExitCode,
}
