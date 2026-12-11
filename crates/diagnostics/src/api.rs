//! §19.1 的 `api/` 目录（对外 API 层）。
//!
//! 三个文件逐字取自 `JPA-05-002 §19.1` 的树：`task_api.rs`、`probe_api.rs`、
//! `event_api.rs`。本目录同样是聚合器，不在此加第四文件。
//!
//! # 本层的唯一职责
//!
//! **把 §20.5 的八条约束做成机器可判的闸门**，而不是把请求转手交给下游的管道。
//! 判定与编排全在既有件里（`planning` 出计划、`policy` 判八要素、`probe::lifecycle`
//! 装卸探针、`ingestion` 收事件、`audit` 记账、`jpa-task` 调度），本层一旦也长出
//! 一份判定，就会出现「API 说可以、闸门说不可以」这种两套真相——而 API 是用户
//! 唯一看得见的那一份。
//!
//! # 计划点名的 `task.rs` 为什么落在 [`task_api`]
//!
//! 计划 §Stage 7 写的是「`task.rs` 把 `DiagnosticTask` 投给 `jpa-task`」，而 §19.1
//! 的树里只有 `api/task_api.rs`。投递动作、§20.1/§20.2 的请求响应 DTO、以及
//! 「幂等 / 取消 / 断连 / 目标退出 / 磁盘不足」五条恢复路径同属一个入口面，
//! 因此全部落在 `task_api.rs`（偏差 **D-190** 的第二项映射）。

pub mod event_api;
pub mod probe_api;
pub mod task_api;

pub use event_api::{
    build_call_tree, empty_tree, page_invocations, query_events, statistics, CallTree,
    CallTreeNode, EventInvocationId, EventQuery, Page, PageResult, RecoveryDisclosure,
    EVENT_ENDPOINTS, MAX_WINDOW_SECS, STATISTICS_METRICS, TIME_RANGE_DISCLOSES,
};
pub use probe_api::{
    install_probe, list_probes, operate_probe, stop_all_probes, ControlAction, ProbeAction,
    ProbeActionReport, ProbeCall, ProbeEndpoint, ProbeListPage, ProbeRow, StopAllReport, StopRow,
    PROBE_ENDPOINTS,
};
pub use task_api::{
    create_task, derive_idempotency_key, disk_headroom_ok, handle_recovery, phase_edge_legal,
    resource_request_for, target_is_bindable, task_definition_for, task_view, ApiRejection,
    CallContext, IdempotencyLedger, MethodSelectorDto, RecoveryOutcome, RecoveryTrigger,
    SamplingDto, TargetIdentityVerdict, TaskReceipt, TaskView, TraceTaskRequest, API_CONSTRAINTS,
    API_SCHEMA_VERSION, DEFAULT_PAGE_LIMIT, MAX_DURATION_SECS, MAX_PAGE_LIMIT,
};
