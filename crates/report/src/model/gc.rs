//! `gc` 域的报告 DTO（C10 / **D-338** 自 `application/src/gc_service.rs` 迁出）。
//!
//! 这里只放**数据形状**：判定与取数仍住 application 的 service，本层不做
//! 计算，也不补数据——计划 §Stage 8 写明「纯渲染迁移」。
//! application 侧以 `pub use jpa_report::model::gc::{…}` 保留既有路径。

use jpa_kernel::ExitCode;

/// 单收集器臂的产品视图（合并 MetricBundle + EfficiencyBundle 的同 family 字段）。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct CollectorArmSummary {
    pub family: String,
    pub event_count: u64,
    pub allocation_rate_bps: Option<f64>,
    pub promotion_rate_bps: Option<f64>,
    pub occupancy_avg: Option<f64>,
    pub occupancy_max: Option<f64>,
    pub occupancy_p95: Option<f64>,
    pub cause_counts: Vec<(String, u64)>,
    /// STW 总时长（毫秒，亚毫秒精度；口径见 `jpa_analysis_gc::efficiency::CollectorArm::stw_total_ms`）
    pub stw_total_ms: f64,
    /// 进 STW 统计的停顿记录数（口径单一出处在
    /// `jpa_analysis_gc::efficiency::compute` 的文档注释）
    ///
    /// 与 `event_count` 不同：后者按 metric 层口径把相位与 cause 记录一并计入，
    /// 拿它当 GC 次数会高估（POC-16 正式臂对账时踩到的就是这两者的差）。
    pub stw_events: u64,
    /// GC 周期数 = 「这个臂跑了几次 GC」（冻结口径的 `count`）
    pub gc_cycles: u64,
    /// 平均单次停顿（毫秒）= `stw_total_ms / stw_events`；无停顿 → `None`
    pub avg_pause_ms: Option<f64>,
    /// 单次最长停顿（毫秒）；无带时长的停顿记录 → `None`
    pub max_pause_ms: Option<f64>,
    pub overhead: Option<f64>,
    pub frequency_per_sec: Option<f64>,
    /// 该臂回收字节总量（POC-16 冻结口径的 `reclaimed_total_mb` 来源）
    pub reclaimed_total_bytes: u64,
    pub avg_reclaimed_bytes: Option<f64>,
    pub avg_reclaim_ratio: Option<f64>,
}

/// 一次 GC 分析的完整产物。
#[derive(Debug, Clone, serde::Serialize)]
pub struct GcAnalysisReport {
    /// 输入事件计数（过滤前）
    pub input_events: u64,
    /// 过滤后事件计数
    pub analyzed_events: u64,
    /// 过滤窗口起点（来自 [`GcAnalyzeOptions`]，`None` = 不限）
    pub window_start_ms: Option<i64>,
    /// 过滤窗口终点（epoch 毫秒，`None` = 不限）
    pub window_end_ms: Option<i64>,
    /// **实测**观测跨度起点（第一个带时间戳的 GC 事件）
    ///
    /// 与上面两项不是一回事：`window_*` 是 caller 指定的过滤条件，`observed_*`
    /// 是数据实际铺开的那段。三入口对账要用后者做分母（POC-16 正式臂的
    /// `window_minutes` 就是这个跨度）。
    pub observed_start_ms: Option<i64>,
    /// 实测观测跨度终点
    pub observed_end_ms: Option<i64>,
    /// 按 CollectorFamily 分臂（合并两组指标）
    pub arms: Vec<CollectorArmSummary>,
    /// 口径 caveat（含效率层的 `DISCLAIMER` 常量原文）
    pub caveats: Vec<String>,
    /// 退出码（JPA-06-002 §23.1）：`Success` = 全量可分析；`PartialSuccess` = 有
    /// Unknown family / 窗口未闭合；`DataIncomplete` = 输入空集（合法答复）
    pub exit_code: ExitCode,
}

impl GcAnalysisReport {
    /// 实测观测跨度（毫秒）：两个端点任一未知 → `None`（没数据不等于 0，
    /// 拿 0 当分母会把「跨度未知」误读成「跨度为零」）。
    #[must_use]
    pub fn observed_span_ms(&self) -> Option<i64> {
        match (self.observed_start_ms, self.observed_end_ms) {
            (Some(start), Some(end)) if end >= start => Some(end - start),
            _ => None,
        }
    }
}
