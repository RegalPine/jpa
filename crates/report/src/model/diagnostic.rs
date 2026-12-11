//! `diagnostic` 域的报告 DTO（C10 / **D-338** 自 `application/src/diagnostic_service.rs` 迁出）。
//!
//! 这里只放**数据形状**：判定与取数仍住 application 的 service，本层不做
//! 计算，也不补数据——计划 §Stage 8 写明「纯渲染迁移」。
//! application 侧以 `pub use jpa_report::model::diagnostic::{…}` 保留既有路径。

use jpa_kernel::ExitCode;
use serde::Serialize;

/// 一次诊断准入的报告（沿用 `InspectReport` 风格：`confidence_limit` + Partial Result +
/// 非零退出码来自判红要素）。
#[derive(Debug, Clone, Serialize)]
pub struct DiagnoseReport {
    /// 三条免责段（顺序固定，排在任何计数之前；与 monitor 同源，一份真相）。
    pub disclaimers: Vec<String>,
    /// 诊断命令标签。
    pub operation: &'static str,
    /// 目标 PID（仅定位句柄，非身份）。
    pub pid: u32,
    /// 映射到的 §17.3 能力标签。
    pub capability: String,
    /// 影响档标签（§4.8）。
    pub impact_severity: &'static str,
    /// 八要素是否全过。
    pub admitted: bool,
    /// 判红的要素标签（按 `GATE_ORDER` 顺序；空 = 全过）。
    pub refusals: Vec<&'static str>,
    /// 审计引用 ID（`event_ref`，未授权/超预算时也要能回查——这是计划的硬要求）。
    pub audit_ref: Option<String>,
    /// 决策链引用 ID（回指「为什么拒」那条判定线）。
    pub decision_ref: Option<String>,
    /// 闸门结论线在审计链上的序号（与其余操作审计同序）。
    pub audit_sequence: Option<u64>,
    /// 结论置信度上限（人读串）。
    pub confidence_limit: String,
    /// 部分结果（被拒 ⇒ true；放行但真机采集未跑 ⇒ 亦 true）。
    pub partial: bool,
    /// 退出码（取判红要素自己的映射，非入口硬编码；`kernel::ExitCode` 语义）。
    pub exit_code: ExitCode,
}
