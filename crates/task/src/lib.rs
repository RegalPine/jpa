//! 任务系统（JPA-07-006、JPA-09-002 WP-P1-006 / WP-P1-007）。
//!
//! 结构差异登记：JPA-07-006 §20.1 要求 9 个独立 crate，而 JPA-09-003 §4.2 的建 crate
//! 清单只有单一 `task`。本仓库按 JPA-09-003 采用单 crate 分模块，模块内文件名沿用
//! §20.1：`core`（definition / context / state / progress / transition / lifecycle /
//! recovery）、`manager`、`scheduler`（queue / priority / fairness / dispatcher）、
//! `resource`（budget / allocation / admission / pressure）、
//! `concurrency`（并发预算与背压，JPA-07-005 §12.5）、
//! `worker`（async_worker / cpu_worker / blocking_worker）、`persistence`。

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod concurrency;
pub mod core;
pub mod manager;
pub mod persistence;
pub mod resource;
pub mod scheduler;
pub mod worker;

pub use jpa_kernel as kernel;

pub use concurrency::{
    BackpressureSignal, ClassLimit, ConcurrencyBudget, ConcurrencyLimits, ConcurrencyPermit,
    SchedulerClass,
};
pub use core::context::TaskContext;
pub use core::definition::{
    ExecutionClass, RecoveryPolicy, RetryPolicy, TaskDefinition, TaskPriority, TaskType,
};
pub use core::lifecycle::{DeadlineKind, TaskRecord};
pub use core::progress::TaskProgress;
pub use core::recovery::{
    recover_one, CheckpointProbe, RecoveryDecision, RecoveryReport, RecoveryStep,
};
pub use core::state::{OperationSource, TaskState, TransitionRecord};
pub use core::transition;
pub use manager::{
    demo_iterations, is_demo_type, AdmissionEnvironment, CancelEffect, ManagerSnapshot,
    SubmitReceipt, TaskManager,
};
pub use persistence::{
    InMemoryTaskRepository, TaskCheckpoint, TaskExecution, TaskFilter, TaskRepository,
};
pub use resource::{
    handle_demand_for, reserve_disk, Admission, AdmissionDecision, Allocation, DiskReservation,
    EnvironmentProbe, HandleBudget, HandleGuard, LimitKind, Pressure, PressureLevel,
    ResourceBudget, ResourceExhausted, ResourceLedger, ResourceQuota,
};
pub use scheduler::{Dispatch, FairnessPolicy, QueueEntry, SchedulerStats, TaskQueue};
pub use worker::{
    heavy_work, route, BlockingPool, Cancelable, CancellationToken, CpuPool, JobHandle, PoolStats,
    WorkerHost, WorkerKind, WorkerRouting,
};

#[cfg(feature = "sqlite")]
pub use persistence::SqliteTaskRepository;
