//! 资源预算、分配账本、准入与压力（JPA-07-006 §8、JPA-07-008 §5/§18.4）。
//!
//! WP-P1-007 已补齐**真实计量**（关闭 R-15）：
//! - RSS 双源来自 [`jpa_kernel::procres`]（`getrusage` + 计数分配器），不再用估算值；
//! - 磁盘余量来自 `statvfs` 的 `f_bavail` 减写前水位；
//! - 句柄来自 `getrlimit(RLIMIT_NOFILE)` + [`HandleGuard`] 的 RAII 自计；
//! - 并发预算与背压见 [`crate::concurrency`]。
//!
//! 上限击穿的结果是 [`Admission::Denied`]：**先拒绝并给出明确限制状态**，
//! 不允许排队到卡死（JPA-07-005 §12.5 同口径）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use jpa_kernel::{
    check_memory_evidence, usable_disk_bytes, DiskHeadroom, ExitCode, JpaError, MemoryEvidence,
    QualityState, TaskId, Timestamp,
};

use crate::core::definition::{ResourceRequest, TaskPriority};

/// 一组资源配额（§8.2/§8.3）。字节与单元均为裸计数，不携带单位语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ResourceQuota {
    /// CPU 单元
    pub cpu_units: u32,
    /// 内存字节
    pub memory_bytes: u64,
    /// I/O 权重
    pub io_weight: u32,
    /// 磁盘字节
    pub disk_bytes: u64,
}

impl ResourceQuota {
    /// 全零配额。
    pub const fn zero() -> Self {
        Self {
            cpu_units: 0,
            memory_bytes: 0,
            io_weight: 0,
            disk_bytes: 0,
        }
    }

    /// 由任务申请转换（丢弃 `max_parallelism`，它不是配额维度）。
    pub const fn from_request(request: &ResourceRequest) -> Self {
        Self {
            cpu_units: request.cpu_units,
            memory_bytes: request.memory_bytes,
            io_weight: request.io_weight,
            disk_bytes: request.disk_bytes,
        }
    }

    /// 逐项饱和相加。
    pub fn saturating_add(self, other: ResourceQuota) -> Self {
        Self {
            cpu_units: self.cpu_units.saturating_add(other.cpu_units),
            memory_bytes: self.memory_bytes.saturating_add(other.memory_bytes),
            io_weight: self.io_weight.saturating_add(other.io_weight),
            disk_bytes: self.disk_bytes.saturating_add(other.disk_bytes),
        }
    }

    /// 逐项饱和相减（下界 0）。
    pub fn saturating_sub(self, other: ResourceQuota) -> Self {
        Self {
            cpu_units: self.cpu_units.saturating_sub(other.cpu_units),
            memory_bytes: self.memory_bytes.saturating_sub(other.memory_bytes),
            io_weight: self.io_weight.saturating_sub(other.io_weight),
            disk_bytes: self.disk_bytes.saturating_sub(other.disk_bytes),
        }
    }

    /// 是否每一项都不超过 `limit`。
    pub fn fits_within(self, limit: ResourceQuota) -> bool {
        self.cpu_units <= limit.cpu_units
            && self.memory_bytes <= limit.memory_bytes
            && self.io_weight <= limit.io_weight
            && self.disk_bytes <= limit.disk_bytes
    }

    /// 逐维度取上界收缩（用于 `ACCEPT_WITH_LIMIT`）。
    pub fn clamp_to(self, limit: ResourceQuota) -> Self {
        Self {
            cpu_units: self.cpu_units.min(limit.cpu_units),
            memory_bytes: self.memory_bytes.min(limit.memory_bytes),
            io_weight: self.io_weight.min(limit.io_weight),
            disk_bytes: self.disk_bytes.min(limit.disk_bytes),
        }
    }
}

/// 资源预算（§8.3 Total / Reserved）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceBudget {
    /// 物理与策略上限
    pub total: ResourceQuota,
    /// 为交互/关键任务保留的量（§5.4：优先级不是无限抢占权限，但需要保底）
    pub reserved: ResourceQuota,
}

impl ResourceBudget {
    /// 构造预算；保留额逐项夹到总量之内，避免配置自相矛盾。
    pub fn new(total: ResourceQuota, reserved: ResourceQuota) -> Self {
        Self {
            total,
            reserved: reserved.clamp_to(total),
        }
    }

    /// 指定优先级下的可用上限：P0/P1 可动用保留额，其余不可（§5.4 保底语义）。
    pub fn available_for(&self, allocated: ResourceQuota, priority: TaskPriority) -> ResourceQuota {
        let base = self.total.saturating_sub(allocated);
        if priority.may_preempt_background() {
            base
        } else {
            base.saturating_sub(self.reserved)
        }
    }
}

/// 压力档位（§8.3 Pressure）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PressureLevel {
    /// 宽松
    Low,
    /// 偏高
    Moderate,
    /// 紧张
    High,
    /// 危险
    Critical,
}

impl PressureLevel {
    /// 规范标签。
    pub fn label(self) -> &'static str {
        match self {
            PressureLevel::Low => "LOW",
            PressureLevel::Moderate => "MODERATE",
            PressureLevel::High => "HIGH",
            PressureLevel::Critical => "CRITICAL",
        }
    }

    /// 该档位是否要求后台维护任务让路（§8.5）。
    pub const fn yields_background(self) -> bool {
        matches!(self, PressureLevel::High | PressureLevel::Critical)
    }
}

/// 资源压力读数。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Pressure {
    /// CPU 使用率（0.0~1.0，可 >1 表示超额）
    pub cpu: f64,
    /// 内存使用率
    pub memory: f64,
    /// I/O 权重使用率
    pub io: f64,
    /// 综合档位
    pub level: PressureLevel,
}

impl Pressure {
    /// 由使用率构造，按 0.60 / 0.85 / 0.95 三档阈值定级（取最坏维度）。
    pub fn from_ratios(cpu: f64, memory: f64, io: f64) -> Self {
        let worst = cpu.max(memory).max(io);
        let level = if worst >= 0.95 {
            PressureLevel::Critical
        } else if worst >= 0.85 {
            PressureLevel::High
        } else if worst >= 0.60 {
            PressureLevel::Moderate
        } else {
            PressureLevel::Low
        };
        Self {
            cpu,
            memory,
            io,
            level,
        }
    }

    /// 由已分配量与预算推导压力。
    pub fn from_allocation(allocated: ResourceQuota, budget: &ResourceBudget) -> Self {
        let ratio = |used: u64, total: u64| -> f64 {
            if total == 0 {
                0.0
            } else {
                used as f64 / total as f64
            }
        };
        Self::from_ratios(
            ratio(
                u64::from(allocated.cpu_units),
                u64::from(budget.total.cpu_units),
            ),
            ratio(allocated.memory_bytes, budget.total.memory_bytes),
            ratio(
                u64::from(allocated.io_weight),
                u64::from(budget.total.io_weight),
            ),
        )
    }
}

/// 准入结论（§8.4）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Admission {
    /// 全额放行
    Accept,
    /// 降级放行，附带实际授予的配额
    AcceptWithLimit(ResourceQuota),
    /// 排队等待资源
    Queue,
    /// 拒绝，附带原因
    Reject(String),
    /// 硬上限已耗尽：携带**哪一条上限、限额、当前用量、申请量**，
    /// 使拒绝可行动而不是一句“资源不足”。与 `Reject` 的区别在于
    /// `Reject` 是申请本身不合法/不可满足，`Denied` 是环境当前不允许。
    Denied(ResourceExhausted),
}

impl Admission {
    /// 是否可立即执行。
    pub fn is_granted(&self) -> bool {
        matches!(self, Admission::Accept | Admission::AcceptWithLimit(_))
    }

    /// 实际授予的配额；`None` 表示未授予。
    pub fn granted(&self, requested: ResourceQuota) -> Option<ResourceQuota> {
        match self {
            Admission::Accept => Some(requested),
            Admission::AcceptWithLimit(quota) => Some(*quota),
            _ => None,
        }
    }

    /// 规范标签，用于审计与 CLI 输出。
    pub fn label(&self) -> &'static str {
        match self {
            Admission::Accept => "ACCEPT",
            Admission::AcceptWithLimit(_) => "ACCEPT_WITH_LIMIT",
            Admission::Queue => "QUEUE",
            Admission::Reject(_) => "REJECT",
            Admission::Denied(_) => "DENIED",
        }
    }

    /// 拒绝/ denial 的人读原因（放行时为空串）。
    pub fn reason(&self) -> String {
        match self {
            Admission::Reject(detail) => detail.clone(),
            Admission::Denied(exhausted) => exhausted.summary(),
            _ => String::new(),
        }
    }
}

/// 准入决策：结论 + §8.4 七步的逐步痕迹。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionDecision {
    /// 结论
    pub admission: Admission,
    /// 授予配额（未授予时为零）
    pub granted: ResourceQuota,
    /// 命中的步骤序号（1~7）
    pub step: u8,
    /// 人读说明
    pub detail: String,
}

impl AdmissionDecision {
    /// 是否放行。
    pub fn is_granted(&self) -> bool {
        self.admission.is_granted()
    }
}

/// 单次分配记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Allocation {
    /// 归属任务
    pub task_id: TaskId,
    /// 授予配额
    pub quota: ResourceQuota,
    /// 授予时刻
    pub granted_at: Timestamp,
}

/// 分配账本 + held 字节记账（§8.3 Allocated / JPA-07-008 §5）。
#[derive(Debug, Default)]
pub struct ResourceLedger {
    allocations: HashMap<TaskId, Allocation>,
    held_bytes: HashMap<TaskId, u64>,
    allocated: ResourceQuota,
    held_total: u64,
}

impl ResourceLedger {
    /// 空账本。
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前已分配配额合计。
    pub fn allocated(&self) -> ResourceQuota {
        self.allocated
    }

    /// 当前 held 字节合计。
    pub fn held_bytes_total(&self) -> u64 {
        self.held_total
    }

    /// 某任务当前 held 字节。
    pub fn held_bytes_of(&self, task_id: TaskId) -> u64 {
        self.held_bytes.get(&task_id).copied().unwrap_or(0)
    }

    /// 在册分配数。
    pub fn len(&self) -> usize {
        self.allocations.len()
    }

    /// 是否空账本。
    pub fn is_empty(&self) -> bool {
        self.allocations.is_empty()
    }

    /// 记账授予。
    pub fn grant(&mut self, task_id: TaskId, quota: ResourceQuota) -> Allocation {
        let entry = Allocation {
            task_id,
            quota,
            granted_at: Timestamp::now(),
        };
        self.allocated = self.allocated.saturating_add(quota);
        self.allocations.insert(task_id, entry.clone());
        entry
    }

    /// 回收分配，返回被回收的配额；未登记时返回零配额（幂等）。
    pub fn release(&mut self, task_id: TaskId) -> ResourceQuota {
        let Some(entry) = self.allocations.remove(&task_id) else {
            return ResourceQuota::zero();
        };
        self.allocated = self.allocated.saturating_sub(entry.quota);
        let held = self.held_bytes.remove(&task_id).unwrap_or(0);
        self.held_total = self.held_total.saturating_sub(held);
        entry.quota
    }

    /// 增加 held 字节；超过授予内存时返回资源不足错误（退出码 10）。
    pub fn charge(&mut self, task_id: TaskId, bytes: u64) -> Result<(), JpaError> {
        let granted = self
            .allocations
            .get(&task_id)
            .map(|a| a.quota.memory_bytes)
            .unwrap_or(0);
        let current = self.held_bytes.get(&task_id).copied().unwrap_or(0);
        let next = current.saturating_add(bytes);
        if next > granted {
            return Err(JpaError::resource_exhausted(format!(
                "任务 held 字节超出授予配额: {next} > {granted}"
            ))
            .with_operation("resource.charge")
            .with_module("jpa-task")
            .with_task_id(task_id)
            .with_exit_code(ExitCode::ResourceLimit)
            .with_diagnostic("held_bytes", next.to_string())
            .with_diagnostic("granted_bytes", granted.to_string()));
        }
        self.held_bytes.insert(task_id, next);
        self.held_total = self.held_total.saturating_add(bytes);
        Ok(())
    }

    /// 释放 held 字节，夹到该任务已记账值。
    pub fn discharge(&mut self, task_id: TaskId, bytes: u64) -> u64 {
        let current = self.held_bytes.get(&task_id).copied().unwrap_or(0);
        let freed = current.min(bytes);
        self.held_bytes.insert(task_id, current - freed);
        self.held_total = self.held_total.saturating_sub(freed);
        freed
    }

    /// 当前压力读数。
    pub fn pressure(&self, budget: &ResourceBudget) -> Pressure {
        Pressure::from_allocation(self.allocated, budget)
    }

    /// 按 §8.4 七步做准入判定。
    pub fn admit(
        &self,
        request: &ResourceRequest,
        priority: TaskPriority,
        budget: &ResourceBudget,
    ) -> AdmissionDecision {
        // 第 1 步：参数验证
        if let Err(err) = request.validate() {
            return AdmissionDecision {
                admission: Admission::Reject(err.summary().to_string()),
                granted: ResourceQuota::zero(),
                step: 1,
                detail: "参数验证未通过".to_string(),
            };
        }
        let requested = ResourceQuota::from_request(request);

        // 第 2 步：计算可用量
        let available = budget.total.saturating_sub(self.allocated);

        // 第 3 步：压力评估
        let pressure = Pressure::from_allocation(self.allocated, budget);

        // 第 4 步：优先级判定。保留额是总量内的切块：
        // P0/P1 可动用保留额，其余优先级必须让出保留额。
        let headroom = if priority.may_preempt_background() {
            available.saturating_add(budget.reserved)
        } else {
            available.saturating_sub(budget.reserved)
        };

        // 第 5 步：超过硬上限的申请直接拒绝，排队也永远不会满足
        let ceiling = budget.total;
        if !requested.fits_within(ceiling) {
            return AdmissionDecision {
                admission: Admission::Reject(format!(
                    "申请超过资源上限: cpu {}/{} mem {}/{} disk {}/{}",
                    requested.cpu_units,
                    ceiling.cpu_units,
                    requested.memory_bytes,
                    ceiling.memory_bytes,
                    requested.disk_bytes,
                    ceiling.disk_bytes
                )),
                granted: ResourceQuota::zero(),
                step: 5,
                detail: "硬上限不可突破".to_string(),
            };
        }

        // 第 6 步：结果分流
        if requested.fits_within(headroom) {
            if pressure.level == PressureLevel::Critical {
                return AdmissionDecision {
                    admission: Admission::Queue,
                    granted: ResourceQuota::zero(),
                    step: 3,
                    detail: format!("压力 {}，即使数量够也需等待回落", pressure.level.label()),
                };
            }
            // 第 7 字段由调用方写入审计
            return AdmissionDecision {
                admission: Admission::Accept,
                granted: requested,
                step: 6,
                detail: format!("压力 {}，可用量满足申请", pressure.level.label()),
            };
        }
        let clamped = requested.clamp_to(headroom);
        if clamped.cpu_units >= 1 && priority != TaskPriority::P5Maintenance {
            return AdmissionDecision {
                admission: Admission::AcceptWithLimit(clamped),
                granted: clamped,
                step: 6,
                detail: format!(
                    "可用量不足以满足 {} 单元，降级授予 {} 单元",
                    requested.cpu_units, clamped.cpu_units
                ),
            };
        }
        AdmissionDecision {
            admission: Admission::Queue,
            granted: ResourceQuota::zero(),
            step: 5,
            detail: "无可降级空间，排队等待资源回落".to_string(),
        }
    }
}

// ===========================================================================
// 真实上限（WP-P1-007）：拒绝必须携带「哪一条、限额、当前用量、缺口」
// ===========================================================================

/// 被击穿的上限类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LimitKind {
    /// 常驻内存（RSS 实测）
    MemoryRss,
    /// 磁盘写前水位
    DiskSpace,
    /// 文件句柄表
    Handles,
    /// async 并发预算
    AsyncSlots,
    /// blocking 并发预算
    BlockingSlots,
    /// cpu 并发预算
    CpuSlots,
    /// 队列深度水位
    QueueDepth,
}

impl LimitKind {
    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            LimitKind::MemoryRss => "MEMORY_RSS",
            LimitKind::DiskSpace => "DISK_SPACE",
            LimitKind::Handles => "HANDLES",
            LimitKind::AsyncSlots => "ASYNC_SLOTS",
            LimitKind::BlockingSlots => "BLOCKING_SLOTS",
            LimitKind::CpuSlots => "CPU_SLOTS",
            LimitKind::QueueDepth => "QUEUE_DEPTH",
        }
    }

    /// 是否属于并发预算（由 [`crate::concurrency`] 持有）。
    pub const fn is_concurrency(self) -> bool {
        matches!(
            self,
            LimitKind::AsyncSlots | LimitKind::BlockingSlots | LimitKind::CpuSlots
        )
    }
}

/// 一次资源耗尽的完整证据。
///
/// 只说「资源不足」无法让用户采取行动；这里强制携带四个数值，
/// 使「调哪一项配置」可以直接从输出里读出来。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceExhausted {
    /// 哪一条上限
    pub kind: LimitKind,
    /// 该上限的限额
    pub limit: u64,
    /// 当前已用量
    pub used: u64,
    /// 本次申请量
    pub requested: u64,
}

impl ResourceExhausted {
    /// 构造。
    pub const fn new(kind: LimitKind, limit: u64, used: u64, requested: u64) -> Self {
        Self {
            kind,
            limit,
            used,
            requested,
        }
    }

    /// 缺口：`used + requested − limit`（饱和到 0）。
    pub const fn shortfall(&self) -> u64 {
        self.used
            .saturating_add(self.requested)
            .saturating_sub(self.limit)
    }

    /// 人读摘要，进入审计与 CLI 输出。
    pub fn summary(&self) -> String {
        format!(
            "{} 已耗尽: 限额 {} 已用 {} 申请 {}（缺 {}）",
            self.kind.label(),
            self.limit,
            self.used,
            self.requested,
            self.shortfall()
        )
    }

    /// 转为统一错误（`ErrorKind::ResourceExhausted` → 退出码 `RESOURCE_LIMIT`）。
    pub fn to_error(&self) -> JpaError {
        JpaError::resource_exhausted(self.summary())
            .with_exit_code(ExitCode::ResourceLimit)
            .with_operation("resource.admit")
            .with_diagnostic("limit_kind", self.kind.label())
            .with_diagnostic("limit", self.limit.to_string())
            .with_diagnostic("used", self.used.to_string())
            .with_diagnostic("requested", self.requested.to_string())
    }

    /// 由拒绝结论生成。
    pub fn from_decision(denied: &Admission) -> Option<&ResourceExhausted> {
        match denied {
            Admission::Denied(exhausted) => Some(exhausted),
            _ => None,
        }
    }
}

/// 句柄预算：`getrlimit(RLIMIT_NOFILE)` 给上限，[`HandleGuard`] 给自计用量。
///
/// 不依赖跟踪 `File` 对象（std 不提供全局 fd 清单），而是让**每一次打开**必须
/// 先取 guard：拿不到就不打开。这是能在纯 Rust 里做到的硬上限。
#[derive(Debug)]
pub struct HandleBudget {
    limit: u64,
    in_use: Arc<AtomicU64>,
    source: &'static str,
}

impl HandleBudget {
    /// 平台报告不了时的默认上限（保守值，不是伪造的无限）。
    pub const FALLBACK_LIMIT: u64 = 256;
    /// 留给标准流、日志、临时文件的余量。
    pub const DEFAULT_HEADROOM: u64 = 32;
    /// 单任务基线句柄需求（stdin/stdout 之外的工作文件）。
    pub const DEFAULT_HANDLES_PER_TASK: u64 = 16;

    /// 读取真实上限并留出余量。
    pub fn from_process() -> Self {
        match jpa_kernel::file_handle_limit() {
            Ok(Some(soft)) if soft > Self::DEFAULT_HEADROOM => Self::with_reserve(
                soft - Self::DEFAULT_HEADROOM,
                0,
                "getrlimit(RLIMIT_NOFILE).rlim_cur",
            ),
            // 无限或读取失败都不能变成「不限制」：R-15 的教训正是把未知当 0。
            _ => Self::with_reserve(Self::FALLBACK_LIMIT, 0, "fallback"),
        }
    }

    /// 指定上限构造（测试与配置覆盖用）。
    pub fn with_limit(limit: u64) -> Self {
        Self::with_reserve(limit, 0, "configured")
    }

    /// 指定上限与预留构造。
    pub fn with_reserve(limit: u64, headroom: u64, source: &'static str) -> Self {
        Self {
            limit: limit.saturating_sub(headroom),
            in_use: Arc::new(AtomicU64::new(0)),
            source,
        }
    }

    /// 可用上限（已扣除预留）。
    pub const fn limit(&self) -> u64 {
        self.limit
    }

    /// 当前已占句柄数。
    pub fn in_use(&self) -> u64 {
        self.in_use.load(Ordering::Relaxed)
    }

    /// 剩余可分配数。
    pub fn available(&self) -> u64 {
        self.limit.saturating_sub(self.in_use())
    }

    /// 上限来源，进入诊断输出。
    pub const fn source(&self) -> &'static str {
        self.source
    }

    /// 占用 `n` 个句柄；超限返回 [`ResourceExhausted`]。
    ///
    /// 采用「全有或全无」：部分授予会让调用方以为自己拿到了完整表空间。
    pub fn try_acquire(&self, n: u64) -> Result<HandleGuard, ResourceExhausted> {
        // 用 CAS 而不是 load/store：并发提交时必须原子地一起加减，
        // 否则两个任务能同时越过上限（经典 check-then-act 竞态）。
        loop {
            let current = self.in_use.load(Ordering::Acquire);
            if current.saturating_add(n) > self.limit {
                return Err(ResourceExhausted::new(
                    LimitKind::Handles,
                    self.limit,
                    current,
                    n,
                ));
            }
            if self
                .in_use
                .compare_exchange_weak(current, current + n, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Ok(HandleGuard {
                    in_use: Arc::clone(&self.in_use),
                    count: n,
                });
            }
        }
    }

    /// 对一次任务申请做句柄准入（需求由 [`handle_demand_for`] 估算）。
    pub fn admit(&self, request: &ResourceRequest) -> AdmissionDecision {
        let needed = handle_demand_for(request);
        match self.try_acquire(needed) {
            Ok(_) => {
                // 立即归还：这里只回答「能不能拿到」，真正持有由调用方 guard 负责。
                AdmissionDecision {
                    admission: Admission::Accept,
                    granted: ResourceQuota::zero(),
                    step: 2,
                    detail: format!("句柄余量充足: 需 {needed} 可用 {}", self.available()),
                }
            }
            Err(exhausted) => AdmissionDecision {
                admission: Admission::Denied(exhausted.clone()),
                granted: ResourceQuota::zero(),
                step: 2,
                detail: exhausted.summary(),
            },
        }
    }
}

impl Default for HandleBudget {
    fn default() -> Self {
        Self::from_process()
    }
}

/// 单任务句柄需求：基线 + 并行度（每个并行分片至少一个输入文件）。
pub fn handle_demand_for(request: &ResourceRequest) -> u64 {
    HandleBudget::DEFAULT_HANDLES_PER_TASK.saturating_add(u64::from(request.max_parallelism.max(1)))
}

/// RAII 句柄额度守卫：离开作用域自动归还。
#[derive(Debug)]
pub struct HandleGuard {
    in_use: Arc<AtomicU64>,
    count: u64,
}

impl HandleGuard {
    /// 本次占用的额度。
    pub const fn count(&self) -> u64 {
        self.count
    }
}

impl Drop for HandleGuard {
    fn drop(&mut self) {
        // 手写 CAS 循环：`fetch_update` 已废弃（改名 `try_update`），
        // 而 `try_update` 高于 MSRV 1.85。
        loop {
            let current = self.in_use.load(Ordering::Acquire);
            let next = current.saturating_sub(self.count);
            if self
                .in_use
                .compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                break;
            }
        }
    }
}

/// 写前磁盘预留的判定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskReservation {
    /// 目标路径
    pub path: PathBuf,
    /// 扣水位后的余量
    pub headroom: DiskHeadroom,
    /// 申请写入字节
    pub needed: u64,
}

impl DiskReservation {
    /// 是否放行。
    pub const fn granted(&self) -> bool {
        self.headroom.can_write(self.needed)
    }

    /// 剩余可写（判定后）。
    pub const fn remaining(&self) -> u64 {
        self.headroom.usable_bytes
    }
}

/// 读真实余量并判定能否写入 `needed`（§18.4：写前预留，不是写失败后回滚）。
pub fn reserve_disk(
    path: &Path,
    needed: u64,
    watermark_bytes: u64,
) -> Result<DiskReservation, JpaError> {
    let headroom = usable_disk_bytes(path, watermark_bytes)?;
    Ok(DiskReservation {
        path: path.to_path_buf(),
        headroom,
        needed,
    })
}

/// 一次准入的真实环境读数。
#[derive(Debug, Clone)]
pub struct EnvironmentProbe {
    /// RSS 双源证据
    pub memory: MemoryEvidence,
    /// 句柄已用量
    pub handles_in_use: u64,
    /// 句柄上限
    pub handle_limit: u64,
    /// 磁盘判定（未指定路径时为 `None`）
    pub disk: Option<DiskReservation>,
}

impl EnvironmentProbe {
    /// 采集一次读数。磁盘路径为 `None` 时跳过该项（不伪造一个「看起来健康」的值）。
    pub fn capture(
        disk_path: Option<&Path>,
        needed_disk_bytes: u64,
        watermark_bytes: u64,
        handles: &HandleBudget,
    ) -> Result<Self, JpaError> {
        let disk = match disk_path {
            Some(path) => Some(reserve_disk(path, needed_disk_bytes, watermark_bytes)?),
            None => None,
        };
        Ok(Self {
            memory: check_memory_evidence(),
            handles_in_use: handles.in_use(),
            handle_limit: handles.limit(),
            disk,
        })
    }

    /// 归属给预算的「已用内存」：取两源的较大值（保守）。
    ///
    /// 双源可疑时不择一信任：保守取大值只会提前拒绝，不会放走真正的超支，
    /// 同时 [`quality`] 仍为 `Conflicted`，由 doctor/审计把可疑显式暴露出去。
    pub fn memory_in_use_bytes(&self) -> u64 {
        let os = self
            .memory
            .sample
            .map(|sample| {
                sample
                    .conservative_bytes()
                    .saturating_sub(self.memory.baseline_bytes)
            })
            .unwrap_or(0);
        os.max(self.memory.snapshot.live_bytes)
    }

    /// 内存双源是否可疑。
    pub fn memory_suspicious(&self) -> bool {
        self.memory.check.is_suspicious()
    }

    /// 证据质量（可疑 → `Conflicted`，绝不静默升格为已验证）。
    pub fn quality(&self) -> QualityState {
        self.memory.quality()
    }
}

impl ResourceLedger {
    /// 带真实环境的准入：先看实测上限（内存/磁盘/句柄），再走 §8.4 七步纯算术。
    ///
    /// 顺序是刻意的：账本里的 `allocated` 只反映「我们自己记的量」，而真实上限
    /// 由环境决定（C 侧缓冲、其它进程）。先查环境才能避免「账本说还有余量、
    /// 实际已经打满」这一 R-15 的核心失效模式。
    pub fn admit_real(
        &self,
        request: &ResourceRequest,
        priority: TaskPriority,
        budget: &ResourceBudget,
        env: &EnvironmentProbe,
    ) -> AdmissionDecision {
        // 环境预检 1：内存。以实测 RSS 归属量替代账本估计值。
        let real_memory = env.memory_in_use_bytes().max(self.allocated().memory_bytes);
        let headroom = budget.total.memory_bytes.saturating_sub(real_memory);
        if request.memory_bytes > headroom {
            let exhausted = ResourceExhausted::new(
                LimitKind::MemoryRss,
                budget.total.memory_bytes,
                real_memory,
                request.memory_bytes,
            );
            let mut detail = exhausted.summary();
            if env.memory_suspicious() {
                // 可疑不是静默理由：把它写进决策痕迹，上层可据此降级结论。
                detail = format!("{detail}；{}", env.memory.check.detail());
            }
            return AdmissionDecision {
                admission: Admission::Denied(exhausted),
                granted: ResourceQuota::zero(),
                step: 3,
                detail,
            };
        }

        // 环境预检 2：磁盘写前水位。
        if let Some(reservation) = &env.disk {
            if !reservation.granted() {
                let exhausted = ResourceExhausted::new(
                    LimitKind::DiskSpace,
                    reservation.headroom.available_bytes,
                    reservation.headroom.watermark_bytes,
                    reservation.needed,
                );
                let detail = format!(
                    "{}；写前水位 {} 字节不可动用",
                    exhausted.summary(),
                    reservation.headroom.watermark_bytes
                );
                return AdmissionDecision {
                    admission: Admission::Denied(exhausted),
                    granted: ResourceQuota::zero(),
                    step: 2,
                    detail,
                };
            }
        }

        // 环境预检 3：句柄表。
        let needed_handles = handle_demand_for(request);
        if env.handles_in_use.saturating_add(needed_handles) > env.handle_limit {
            let exhausted = ResourceExhausted::new(
                LimitKind::Handles,
                env.handle_limit,
                env.handles_in_use,
                needed_handles,
            );
            let detail = exhausted.summary();
            return AdmissionDecision {
                admission: Admission::Denied(exhausted),
                granted: ResourceQuota::zero(),
                step: 2,
                detail,
            };
        }

        let mut decision = self.admit(request, priority, budget);
        if env.memory_suspicious() {
            decision.detail = format!("{}；内存双源可疑，置信度已下调", decision.detail);
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use jpa_kernel::MIB;

    const GIB: u64 = 1024 * MIB;

    fn budget(cpu: u32, memory: u64) -> ResourceBudget {
        ResourceBudget {
            total: ResourceQuota {
                cpu_units: cpu,
                memory_bytes: memory,
                io_weight: 10,
                disk_bytes: 1024,
            },
            reserved: ResourceQuota {
                cpu_units: 1,
                memory_bytes: 0,
                io_weight: 0,
                disk_bytes: 0,
            },
        }
    }

    fn request(cpu: u32, memory: u64) -> ResourceRequest {
        ResourceRequest {
            cpu_units: cpu,
            memory_bytes: memory,
            io_weight: 1,
            disk_bytes: 10,
            max_parallelism: cpu,
        }
    }

    #[test]
    fn quota_arithmetic_is_saturating() {
        let a = ResourceQuota {
            cpu_units: 2,
            memory_bytes: 100,
            io_weight: 1,
            disk_bytes: 10,
        };
        let b = ResourceQuota {
            cpu_units: 3,
            memory_bytes: 50,
            io_weight: 2,
            disk_bytes: 5,
        };
        assert_eq!(
            a.saturating_add(b),
            ResourceQuota {
                cpu_units: 5,
                memory_bytes: 150,
                io_weight: 3,
                disk_bytes: 15
            }
        );
        assert_eq!(a.saturating_sub(b).cpu_units, 0, "减法不得下穿零");
        assert!(a.fits_within(b.saturating_add(a)));
        assert!(!b.fits_within(ResourceQuota {
            cpu_units: 1,
            memory_bytes: 0,
            io_weight: 0,
            disk_bytes: 0
        }));
    }

    #[test]
    fn pressure_levels_follow_worst_dimension() {
        assert_eq!(
            Pressure::from_ratios(0.5, 0.5, 0.5).level,
            PressureLevel::Low
        );
        assert_eq!(
            Pressure::from_ratios(0.62, 0.1, 0.1).level,
            PressureLevel::Moderate
        );
        assert_eq!(
            Pressure::from_ratios(0.1, 0.9, 0.1).level,
            PressureLevel::High
        );
        assert_eq!(
            Pressure::from_ratios(0.1, 0.1, 0.99).level,
            PressureLevel::Critical
        );
        assert!(PressureLevel::High.yields_background());
        assert!(!PressureLevel::Moderate.yields_background());
        // 预算为零不得除零
        let empty = ResourceBudget {
            total: ResourceQuota::zero(),
            reserved: ResourceQuota::zero(),
        };
        assert_eq!(
            Pressure::from_allocation(ResourceQuota::zero(), &empty).level,
            PressureLevel::Low
        );
    }

    #[test]
    fn admit_covers_all_four_results() {
        let mut ledger = ResourceLedger::new();
        let b = budget(4, 1000);

        // ACCEPT
        let ok = ledger.admit(&request(2, 400), TaskPriority::P3Normal, &b);
        assert_eq!(ok.admission, Admission::Accept);
        assert_eq!(ok.step, 6);
        ledger.grant(TaskId::new(), ok.granted);

        // QUEUE：量足够但整体压力危险
        let hot = ResourceBudget {
            total: ResourceQuota {
                cpu_units: 2,
                memory_bytes: 1000,
                io_weight: 10,
                disk_bytes: 1024,
            },
            reserved: ResourceQuota::zero(),
        };
        let mut busy = ResourceLedger::new();
        busy.grant(
            TaskId::new(),
            ResourceQuota::from_request(&request(2, 1000)),
        );
        let queued = busy.admit(&request(1, 10), TaskPriority::P3Normal, &hot);
        assert_eq!(queued.admission, Admission::Queue, "{queued:?}");

        // ACCEPT_WITH_LIMIT
        let limited = ledger.admit(&request(4, 400), TaskPriority::P3Normal, &b);
        assert!(
            matches!(limited.admission, Admission::AcceptWithLimit(q) if q.cpu_units == 1),
            "{limited:?}"
        );

        // REJECT：维护级不允许降级
        let rejected = ledger.admit(&request(0, 0), TaskPriority::P3Normal, &b);
        assert!(matches!(rejected.admission, Admission::Reject(_)));
        assert_eq!(rejected.step, 1, "参数验证是第 1 步");
    }

    #[test]
    fn interactive_priority_may_use_reserved_headroom() {
        let b = budget(2, 1000);
        let mut ledger = ResourceLedger::new();
        ledger.grant(
            TaskId::new(),
            ResourceQuota {
                cpu_units: 1,
                memory_bytes: 0,
                io_weight: 0,
                disk_bytes: 0,
            },
        );
        // 剩余 1 + 保留 1 = 2，P0 可满足，P3 只能拿 1
        let critical = ledger.admit(&request(2, 0), TaskPriority::P0Critical, &b);
        assert!(critical.is_granted(), "{critical:?}");
    }

    #[test]
    fn held_bytes_accounting_is_bounded_by_grant() {
        let mut ledger = ResourceLedger::new();
        let task = TaskId::new();
        ledger.grant(
            task,
            ResourceQuota {
                cpu_units: 1,
                memory_bytes: 100,
                io_weight: 1,
                disk_bytes: 1,
            },
        );
        assert!(ledger.charge(task, 60).is_ok());
        assert!(ledger.charge(task, 30).is_ok());
        assert_eq!(ledger.held_bytes_of(task), 90);
        let err = ledger.charge(task, 20).unwrap_err();
        assert_eq!(err.kind(), jpa_kernel::ErrorKind::ResourceExhausted);
        assert_eq!(err.exit_code(), ExitCode::ResourceLimit);
        assert_eq!(ledger.discharge(task, 40), 40);
        assert_eq!(ledger.held_bytes_total(), 50);
        ledger.release(task);
        assert_eq!(
            ledger.held_bytes_total(),
            0,
            "释放分配必须连带回收 held 记账"
        );
        assert!(ledger.is_empty());
    }

    /// 构造一份内存证据（测试里不依赖真实负载，只需两个源的值）。
    fn evidence(os_peak: u64, live: u64) -> jpa_kernel::MemoryEvidence {
        use jpa_kernel::{AllocatorSnapshot, CrossCheck, MemorySample, DEFAULT_RSS_BASELINE_BYTES};
        jpa_kernel::MemoryEvidence {
            sample: Some(MemorySample {
                peak_bytes: os_peak,
                current_bytes: None,
                source: "test",
            }),
            snapshot: AllocatorSnapshot {
                live_bytes: live,
                peak_bytes: live,
                allocations: 8,
                deallocations: 3,
            },
            check: CrossCheck::evaluate(os_peak, live, true, DEFAULT_RSS_BASELINE_BYTES),
            baseline_bytes: DEFAULT_RSS_BASELINE_BYTES,
        }
    }

    fn probe(
        env_memory: jpa_kernel::MemoryEvidence,
        handles: u64,
        disk: Option<DiskReservation>,
    ) -> EnvironmentProbe {
        EnvironmentProbe {
            memory: env_memory,
            handles_in_use: handles,
            handle_limit: HandleBudget::default().limit(),
            disk,
        }
    }

    #[test]
    fn denied_admission_names_the_limit_that_broke() {
        let exhausted = ResourceExhausted::new(LimitKind::DiskSpace, 100, 90, 30);
        assert_eq!(exhausted.shortfall(), 20, "缺口 = 90+30-100");
        let summary = exhausted.summary();
        assert!(summary.contains("DISK_SPACE"), "{summary}");
        assert!(summary.contains("20"), "摘要必须带可行动的缺口: {summary}");

        let admission = Admission::Denied(exhausted.clone());
        assert!(!admission.is_granted());
        assert_eq!(admission.label(), "DENIED");
        assert_eq!(admission.granted(ResourceQuota::zero()), None);
        assert_eq!(
            ResourceExhausted::from_decision(&admission),
            Some(&exhausted)
        );

        let err = exhausted.to_error();
        assert_eq!(err.kind(), jpa_kernel::ErrorKind::ResourceExhausted);
        assert_eq!(err.exit_code(), ExitCode::ResourceLimit);
        // 错误侧走 kernel 的统一码（RESOURCE_LIMIT），准入侧走自己的结论标签（DENIED）：
        // 两者不一致是有意的——一个说明退出原因，一个说明判定结果。
        assert_eq!(err.error_code_label(), "RESOURCE_LIMIT");
        assert_ne!(err.error_code_label(), admission.label());

        let json = serde_json::to_string(&admission).unwrap();
        assert!(
            json.starts_with("{\"DENIED\":{\"kind\":\"DISK_SPACE\""),
            "{json}"
        );
        let back: Admission = serde_json::from_str(&json).unwrap();
        assert_eq!(back, admission);
        assert!(LimitKind::AsyncSlots.is_concurrency());
        assert!(!LimitKind::Handles.is_concurrency());
    }

    #[test]
    fn handle_budget_denies_at_the_limit_and_guards_return_it() {
        let budget = HandleBudget::with_limit(4);
        assert_eq!(budget.source(), "configured");
        assert_eq!(budget.available(), 4);
        let first = budget.try_acquire(3).expect("3 ≤ 4");
        assert_eq!(first.count(), 3);
        assert_eq!(budget.in_use(), 3);
        let denied = budget.try_acquire(2).unwrap_err();
        assert_eq!(denied.kind, LimitKind::Handles);
        assert_eq!(denied.limit, 4);
        assert_eq!(denied.used, 3);
        assert_eq!(denied.shortfall(), 1);
        // 守卫离开作用域后额度必须归还，否则长跑会单调耗尽。
        drop(first);
        assert_eq!(budget.in_use(), 0);
        let held_all = budget.try_acquire(4).expect("4 ≤ 4");
        assert_eq!(budget.available(), 0, "占满后可用必须为 0");
        drop(held_all);
        assert_eq!(budget.in_use(), 0, "守卫离开作用域后必须归零");
    }

    #[test]
    fn concurrent_handle_requests_never_oversubscribe() {
        let budget = Arc::new(HandleBudget::with_limit(10));
        let peak = Arc::new(AtomicU64::new(0));
        let mut threads = Vec::new();
        for _ in 0..8 {
            let budget = Arc::clone(&budget);
            let peak = Arc::clone(&peak);
            threads.push(std::thread::spawn(move || {
                let mut held = Vec::new();
                for _ in 0..200 {
                    if let Ok(guard) = budget.try_acquire(2) {
                        held.push(guard);
                        peak.fetch_max(budget.in_use(), Ordering::Relaxed);
                        if held.len() == 3 {
                            held.clear();
                        }
                    }
                }
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
        assert!(
            peak.load(Ordering::Relaxed) <= 10,
            "check-then-act 竞态让句柄超额: 峰值 {}",
            peak.load(Ordering::Relaxed)
        );
        assert_eq!(budget.in_use(), 0, "所有守卫销毁后必须归零");
    }

    #[test]
    fn disk_watermark_denies_before_the_write_happens() {
        let dir = std::env::temp_dir();
        let roomy = reserve_disk(&dir, 1024, 0).unwrap();
        assert!(roomy.granted(), "真实临时目录应该写得动 1 KiB");
        assert!(roomy.remaining() > 0);

        let available = roomy.headroom.available_bytes;
        let tight = reserve_disk(&dir, 1024, available).unwrap();
        assert!(!tight.granted(), "水位吃掉全部余量后仍放行是错的");
        assert_eq!(tight.headroom.usable_bytes, 0);
        assert_eq!(tight.remaining(), 0);

        let mut ledger = ResourceLedger::new();
        let b = budget(8, 8 * GIB);
        let env = probe(evidence(64 * MIB, 32 * MIB), 0, Some(tight.clone()));
        let decision = ledger.admit_real(&request(1, 1), TaskPriority::P3Normal, &b, &env);
        assert_eq!(
            decision.admission,
            Admission::Denied(ResourceExhausted::new(
                LimitKind::DiskSpace,
                available,
                available,
                1024
            ))
        );
        assert!(decision.detail.contains("写前水位"), "{}", decision.detail);
        // 纯算术的 admit 看不到磁盘：这正是必须走 admit_real 的理由。
        ledger.grant(TaskId::new(), ResourceQuota::zero());
        assert!(ledger
            .admit(&request(1, 1), TaskPriority::P3Normal, &b)
            .is_granted());
    }

    #[test]
    fn admit_real_denies_on_measured_memory_instead_of_ledger_guess() {
        let ledger = ResourceLedger::new();
        let b = budget(8, 512 * MIB);
        // 账本里几乎没记东西，但实测 RSS 已经 900 MiB：纯算术会误放行。
        let env = probe(evidence(900 * MIB, 400 * MIB), 0, None);
        let decision = ledger.admit_real(
            &request(1, 100 * MIB),
            TaskPriority::P1Interactive,
            &b,
            &env,
        );
        let Admission::Denied(exhausted) = &decision.admission else {
            panic!("实测内存超预算必须拒绝: {decision:?}");
        };
        assert_eq!(exhausted.kind, LimitKind::MemoryRss);
        assert_eq!(exhausted.limit, 512 * MIB);
        assert_eq!(decision.step, 3, "内存属于压力评估环节");
        assert_eq!(
            ledger
                .admit(&request(1, 100 * MIB), TaskPriority::P1Interactive, &b)
                .admission,
            Admission::Accept,
            "旧路径看不到真实 RSS"
        );
    }

    #[test]
    fn suspicious_rss_is_reported_and_the_larger_source_wins() {
        // os 900 MiB vs 计数 10 MiB：偏差 > 2× → 可疑，取大值保守判定。
        let env = probe(evidence(900 * MIB, 10 * MIB), 0, None);
        assert!(env.memory_suspicious());
        assert_eq!(env.quality(), jpa_kernel::QualityState::Conflicted);
        assert!(
            env.memory_in_use_bytes() > 800 * MIB,
            "必须取保守的大值: {}",
            env.memory_in_use_bytes()
        );
        let ledger = ResourceLedger::new();
        let b = budget(8, 8 * GIB);
        let decision = ledger.admit_real(&request(1, 64 * MIB), TaskPriority::P3Normal, &b, &env);
        assert!(decision.is_granted(), "余量足够时仍应放行: {decision:?}");
        assert!(
            decision.detail.contains("内存双源可疑"),
            "可疑必须写进决策痕迹: {}",
            decision.detail
        );
    }

    #[test]
    fn probe_does_not_fake_a_disk_reading_when_no_path_is_given() {
        let env = probe(evidence(64 * MIB, 32 * MIB), 0, None);
        assert!(env.disk.is_none(), "未指定路径时不得编造磁盘余量");
        assert!(!env.memory_suspicious());
        assert_eq!(env.quality(), jpa_kernel::QualityState::Verified);
    }

    #[test]
    fn handle_demand_scales_with_parallelism() {
        let mut single = request(1, 1);
        single.max_parallelism = 1;
        let mut wide = request(1, 1);
        wide.max_parallelism = 16;
        assert_eq!(
            handle_demand_for(&wide) - handle_demand_for(&single),
            15,
            "每个并行分片多一个句柄"
        );
        let budget = HandleBudget::with_limit(handle_demand_for(&single));
        assert!(budget.admit(&single).is_granted());
        let denied = budget.admit(&wide);
        assert_eq!(denied.admission.label(), "DENIED");
        assert_eq!(denied.step, 2);
    }
}
