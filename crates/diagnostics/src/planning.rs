//! `planning` —— 诊断计划的生成与预算核算（`JPA-05-002 §19.1` 的
//! `planning/{planner,budget}`）。
//!
//! 两个文件的分工是一句可判定的话：
//!
//! - [`budget`] 回答「**这次追踪最多允许花掉什么**」——把方法数、时长、速率折算成
//!   `domain::diagnostic::ResourceBudget` 的六项上界，并核对 `collector-core::budget`
//!   的全局上限；
//! - [`planner`] 回答「**按 §8.1 十二字段这份计划长什么样**」——生成
//!   `domain::diagnostic::DiagnosticPlan`（含步骤清单、停止条件、授权要求）。
//!
//! # 为什么计划与预算分两个文件
//!
//! 预算是**可独立判定的数值**（缺一项就能拒），计划是**流程描述**。合成一处就会出现
//! 「计划写了八步、预算却空着」这种看起来完整的畸形件：`JPA-05-001 §4.8` 要求的是
//! 高风险操作**在授权前**就得有预算与影响评估，顺序反了授权就没有依据。
//!
//! # 数值来源纪律（`JPA-07-009 §6.4`）
//!
//! 本模块所有阈值都是**可推导量**：要么由请求参数算出（方法数 × 速率 × 时长），
//! 要么引用 `collector-core::budget` 的既有常量。不存在「先写一个好看的数字再凑数据」
//! 的阈值——每个常量旁边的注释必须写明它从哪来。

pub mod budget;
pub mod planner;

pub use budget::{
    budget_for, derive_sizing, estimate_impact, event_record_bytes, reconcile_with_global,
    require_bounded, require_bounded_sampling, SizingDisclosure, TraceSizing, EVENT_RECORD_BYTES,
};
pub use planner::{
    plan_trace, step_inventory, StepSpec, TracePlanRequest, PLAN_STEP_COUNT, STEP_INVENTORY,
};
