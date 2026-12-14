//! 报告 DTO（C10 / **D-338** 自 `application/src/*_service.rs` 迁出的数据形状）。
//!
//! # 为什么 DTO 也要搬
//!
//! 渲染器若留在本 crate 而 DTO 留在 application，就只有两种可能：
//! ① `report → application`（正向依赖）——那本 crate 就经 application 触到
//! storage/data-access，直接违反 C10 的「不依赖 storage」；
//! ② 渲染器改吃 `serde_json::Value`——那类型化的口径就没了，Markdown 表里的
//! 每个字段都要重新猜键名，等于把 P4~P8 钉住的出数口径丢掉。
//! 故取第三条：把**纯数据形状**连同其自带的排版方法（`exit_code()` / `lines()`）
//! 一起搬下来，application 只留取数与组装，并以
//! `pub use jpa_report::model::<域>::{…}` 保留既有路径，使 `application` 的
//! 全部既有用例与入口 import 不必跟着漂移。
//!
//! # 边界
//!
//! 这里没有 service、没有 `&ApplicationService`、没有 I/O：DTO 的构造点全在
//! application 的 service 里（`GcService::analyze` 等）。要改口径就去 service，
//! 在本层加逻辑就是开第二个真相（模块注释与 architecture_guard 的禁边一起守）。

pub mod cpu;
pub mod diagnosis;
pub mod diagnostic;
pub mod gc;
pub mod lock;
pub mod memory;
pub mod monitor;
pub mod thread;
pub mod timeline;
pub mod trace;
