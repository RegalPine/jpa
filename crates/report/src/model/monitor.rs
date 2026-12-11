//! `monitor` 域的报告 DTO（C10 / **D-338** 自 `application/src/monitor_service.rs` 迁出）。
//!
//! 这里只放**数据形状**：判定与取数仍住 application 的 service，本层不做
//! 计算，也不补数据——计划 §Stage 8 写明「纯渲染迁移」。
//! application 侧以 `pub use jpa_report::model::monitor::{…}` 保留既有路径。

use jpa_domain::metric::MetricPoint;
use jpa_kernel::ExitCode;
use serde::Serialize;
use serde_json::Value;

/// 在线监控的免责段（固定顺序，摘要与报告共用）。
pub const MONITOR_DISCLAIMERS: [&str; 3] = [
    "单次快照只给瞬时值，不断言长期趋势",
    "未实测的 JDK 臂不代表不兼容，仅代表本轮无证据",
    "开销画像仅对本机、本负载、本参数成立，不得外推",
];

/// `jpa monitor sample <pid>` 报告（单次快照，携带采到的全部点）。
#[derive(Debug, Clone, Serialize)]
pub struct MonitorSampleReport {
    /// 三条免责段（顺序固定，排在任何计数之前）
    pub disclaimers: Vec<String>,
    /// 目标 PID
    pub pid: u32,
    /// 实际完成的采集轮次
    pub rounds_polled: usize,
    /// 采到的点数
    pub point_count: usize,
    /// 因背压丢弃的采样点数
    pub dropped_points: u64,
    /// 因事件速率上限丢弃的桥侧事件数
    pub dropped_events: u64,
    /// 因解码护栏拒绝的帧数
    pub dropped_frames: u64,
    /// 结论置信度上限（人读串）
    pub confidence_limit: String,
    /// 采到的点（原样 `domain` 契约，序列化）
    pub points: Vec<MetricPoint>,
    /// 存在丢弃或首轮未产出 ⇒ 部分结果
    pub partial: bool,
    /// 退出码（取本报告而非入口硬编码）
    pub exit_code: ExitCode,
}

/// `jpa monitor watch <pid>` 报告（连续采样的汇总，只给计数与丢弃，不回抄全量点）。
#[derive(Debug, Clone, Serialize)]
pub struct MonitorWatchReport {
    /// 三条免责段
    pub disclaimers: Vec<String>,
    /// 目标 PID
    pub pid: u32,
    /// 请求轮次
    pub rounds_requested: usize,
    /// 实际完成轮次（`< requested` 说明受 `§8.1` 间隔钳制，不是失败）
    pub rounds_polled: usize,
    /// 采到的点总数
    pub point_count: usize,
    /// 因背压丢弃的采样点数
    pub dropped_points: u64,
    /// 因事件速率上限丢弃的桥侧事件数
    pub dropped_events: u64,
    /// 因解码护栏拒绝的帧数
    pub dropped_frames: u64,
    /// 结论置信度上限
    pub confidence_limit: String,
    /// 部分结果
    pub partial: bool,
    /// 退出码
    pub exit_code: ExitCode,
}

/// 一条时间序列里的单个采样。
#[derive(Debug, Clone, Serialize)]
pub struct MonitorSeriesSample {
    /// 观测时刻（unix 毫秒；无法读取为 `None`，不用 0 冒充）
    pub timestamp_ms: Option<i64>,
    /// 值（`MetricValue` 的序列化形态）
    pub value: Value,
    /// 证据质量标签
    pub quality: String,
}

/// 按指标聚合的一条曲线。
#[derive(Debug, Clone, Serialize)]
pub struct MonitorSeriesRow {
    /// 指标身份（`MetricId` 的序列化形态）
    pub metric: Value,
    /// 时间有序的采样
    pub samples: Vec<MonitorSeriesSample>,
}

/// `jpa monitor series <pid>` 报告（把点按指标聚成曲线）。
#[derive(Debug, Clone, Serialize)]
pub struct MonitorSeriesReport {
    /// 三条免责段
    pub disclaimers: Vec<String>,
    /// 目标 PID
    pub pid: u32,
    /// 请求轮次
    pub rounds_requested: usize,
    /// 实际完成轮次
    pub rounds_polled: usize,
    /// 采到的点总数
    pub point_count: usize,
    /// 按指标聚合的曲线
    pub series: Vec<MonitorSeriesRow>,
    /// 因背压丢弃的采样点数
    pub dropped_points: u64,
    /// 因事件速率上限丢弃的桥侧事件数
    pub dropped_events: u64,
    /// 因解码护栏拒绝的帧数
    pub dropped_frames: u64,
    /// 结论置信度上限
    pub confidence_limit: String,
    /// 部分结果
    pub partial: bool,
    /// 退出码
    pub exit_code: ExitCode,
}
