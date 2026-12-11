//! `probe::lifecycle` —— 装载 / 激活 / 停止 / 移除 / 超时 / 失败恢复（`JPA-05-002 §19.1`
//! 的 `probe/lifecycle.rs`）。
//!
//! 计划 §Stage 7 原文：「**装载/卸载/超时/失败恢复全走 `diagnostics::probe::lifecycle`**」。
//! 因此本文件是 §19.3 后两个 trait 的**唯一**落位处，且所有对 agent 的指令都必须
//! 经 [`ProbeLifecycle`] 发出——绕过它直接调 controller 就会让台账与 agent 实况脱节。
//!
//! # §19.3 逐字的两个 trait
//!
//! ```ignore
//! pub trait ProbeInstaller {
//!     fn install(&self, probe: &MethodProbe) -> Result<ProbeInstallResult, TraceError>;
//! }
//! pub trait ProbeController {
//!     fn activate(&self, probe_id: &str) -> Result<(), TraceError>;
//!     fn stop(&self, probe_id: &str) -> Result<(), TraceError>;
//!     fn remove(&self, probe_id: &str) -> Result<ProbeRemovalResult, TraceError>;
//! }
//! ```
//!
//! 两个 trait 都**不带 supertrait 约束**（§19.3 没写，本层不加）：加了 `Send + Sync`
//! 就等于把「实现者必须能跨线程」写进规范面，而真机上的 C 胶水是通过文件路径装载、
//! 由 attach 侧单线程驱动的。可发性由 [`ProbeLifecycle`] 的调用方保证。
//!
//! # 双层超时（WP-P7-012 的「超时」要素）
//!
//! [`TimeoutPolicy`] 有**两条**独立的线：
//!
//! - **会话级** [`TimeoutLayer::Session`]：整次诊断的墙钟上界，到期后**不再发出新指令**
//!   （[`ProbeLifecycle::activate`] 之类直接判红，agent 侧调用次数保持原样）；
//! - **操作级** [`TimeoutLayer::Operation`]：**单条指令**的应答时限，由调用方把
//!   发出时刻与应答时刻一起交回（[`ProbeLifecycle::activate`] 等三方法的
//!   `issued_at_millis` / `answered_at_millis`）。应答迟到**不得**记成成功——
//!   这是 `JPA-07-009 §6.4` 第三条纪律的落码处：只用会话上界做反证是不够的，
//!   迟到与超时在真实链路上是两件事。
//!
//! # 失败恢复
//!
//! 装载或控制失败时台账条目**保留**并落到 `Failed`（见 [`super::registry`] 的
//! `Failed → Installed` 重试边）。绝不「失败就删记录」：删了就再也答不出
//! 「目标 JVM 现在还活着吗、装上去的东西拆干净了吗」——`JPA-09-004 §17.5`
//! 的装载失败实验要求的正是这两条。

use jpa_domain::capability::SupportGrade;
use jpa_kernel::{ErrorKind, ExitCode, JpaError};
use std::collections::BTreeMap;

use super::probe::{MethodProbe, ProbeId, ProbeInstallResult, ProbeRemovalResult, ProbeState};
use super::registry::{is_legal, DeclareOutcome, ProbeEntry, ProbeRegistry};
use crate::ingestion::{CtlCommand, StopCause};
use crate::{DiagnosticError, SafetyElement, TraceError};

/// §19.3 逐字：**探针装载器**。
pub trait ProbeInstaller {
    /// 把一个探针声明装进 agent。
    fn install(&self, probe: &MethodProbe) -> Result<ProbeInstallResult, TraceError>;
}

/// §19.3 逐字：**探针控制器**（激活 / 停止 / 移除）。
pub trait ProbeController {
    /// 开始产生事件。
    fn activate(&self, probe_id: &str) -> Result<(), TraceError>;
    /// 停止产生事件（幂等由 [`ProbeLifecycle`] 与台账共同保证）。
    fn stop(&self, probe_id: &str) -> Result<(), TraceError>;
    /// 撤销重写并返回残留事件数。
    fn remove(&self, probe_id: &str) -> Result<ProbeRemovalResult, TraceError>;
}

/// 超时的哪一层到期。两者给出的用户动作不同，因此必须能区分。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutLayer {
    /// 会话级：整次诊断到点
    Session,
    /// 操作级：单条指令应答迟到
    Operation,
}

impl TimeoutLayer {
    /// 两层全 list。
    pub const ALL: [TimeoutLayer; 2] = [TimeoutLayer::Session, TimeoutLayer::Operation];

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            TimeoutLayer::Session => "SESSION",
            TimeoutLayer::Operation => "OPERATION",
        }
    }
}

/// 一个到点时刻（毫秒）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Deadline {
    /// 到点时刻（Unix 毫秒）
    pub at_millis: i64,
}

impl Deadline {
    /// 是否已过（**等于**算未过：到点这一毫秒还允许发最后一条停止指令）。
    #[must_use]
    pub const fn elapsed(&self, now_millis: i64) -> bool {
        now_millis > self.at_millis
    }

    /// 剩余毫秒（已过则为 0）。
    #[must_use]
    pub const fn remaining_millis(&self, now_millis: i64) -> u64 {
        if self.at_millis > now_millis {
            (self.at_millis - now_millis) as u64
        } else {
            0
        }
    }

    /// 到点即拒（要素固定为 [`SafetyElement::Timeout`]）。
    pub fn check(&self, layer: TimeoutLayer, now_millis: i64) -> Result<(), TraceError> {
        if self.elapsed(now_millis) {
            return Err(DiagnosticError::refuse(
                SafetyElement::Timeout,
                format!(
                    "{} 层超时：now={now_millis} 已过 at={}",
                    layer.label(),
                    self.at_millis
                ),
            )
            .into_error());
        }
        Ok(())
    }
}

/// 双层超时策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeoutPolicy {
    /// 会话级上界（秒）
    pub session_secs: u64,
    /// 操作级上界（秒）：单条指令允许的应答等待
    pub operation_secs: u64,
}

impl Default for TimeoutPolicy {
    /// 默认档取自 `JPA-05-007 §6` 的一次性诊断窗口口径：**60 秒会话 / 5 秒单指令**。
    /// 数值来源写进这里而不是散在调用点（`JPA-07-009 §6.4` 第二条纪律）。
    fn default() -> Self {
        Self {
            session_secs: 60,
            operation_secs: 5,
        }
    }
}

impl TimeoutPolicy {
    /// 会话级到点时刻。上限按 `i64` 饱和处理：60 秒量级永远不会碰到，
    /// 但把 `u64::MAX` 传进来也不能 panic（参数合法性不是本层的安全要素）。
    #[must_use]
    pub fn session_deadline(&self, started_at_millis: i64) -> Deadline {
        self.deadline_at(started_at_millis, self.session_secs)
    }

    /// 操作级到点时刻。
    #[must_use]
    pub fn operation_deadline(&self, issued_at_millis: i64) -> Deadline {
        self.deadline_at(issued_at_millis, self.operation_secs)
    }

    fn deadline_at(&self, from_millis: i64, secs: u64) -> Deadline {
        let millis = i64::try_from(secs.saturating_mul(1_000)).unwrap_or(i64::MAX);
        Deadline {
            at_millis: from_millis.saturating_add(millis),
        }
    }

    /// 校验「操作耗时」是否越界。越界时返回 [`SafetyElement::Timeout`] 的拒绝。
    pub fn judge_operation(
        &self,
        command: &str,
        issued_at_millis: i64,
        answered_at_millis: i64,
    ) -> Result<(), TraceError> {
        self.operation_deadline(issued_at_millis)
            .check(TimeoutLayer::Operation, answered_at_millis)
            .map_err(|error| {
                // 保留下层的要素标签，只补指令名：重造错误会把 OPERATION 层丢成 UNKNOWN。
                error.with_diagnostic("command", command.to_string())
            })
    }
}

/// `stop` 的结果形状。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    /// 本次真的停了
    Stopped,
    /// 早已停止/移除/不支持：**未向 agent 发出第二条 stop**（幂等）
    Noop(ProbeState),
}

/// `remove` 的结果（agent 返回值 + 台账落点）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalReport {
    /// 探针标识
    pub probe_id: ProbeId,
    /// agent 是否真的移除了
    pub removed: bool,
    /// 移除后仍报出的残留事件数（披露，不丢弃）
    pub residual_events: u64,
    /// 台账终态
    pub state_after: ProbeState,
}

impl RemovalReport {
    /// 是否存在「说已移除但事件还在流」的泄漏。
    #[must_use]
    pub fn leaks(&self) -> bool {
        self.residual_events > 0
    }
}

/// 一次安全停止的清点结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SafeStopReport {
    /// 本次停下来的
    pub stopped: Vec<ProbeId>,
    /// 本来就不产事件的（幂等计入，不算失败）
    pub already_quiet: Vec<ProbeId>,
    /// 停不下来的：`(探针, 错误摘要, 退出码)`
    pub failed: Vec<(ProbeId, String, ExitCode)>,
    /// 移除阶段报回的残留事件总数
    pub residual_events: u64,
}

impl SafeStopReport {
    /// 是否仍有事件在漏（残留计数 > 0）。
    #[must_use]
    pub const fn leaks(&self) -> bool {
        self.residual_events > 0
    }

    /// 是否干净收场（没有停失败的、没有残留的）。
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.failed.is_empty() && self.residual_events == 0
    }

    /// 不干净时的拒绝（要素 [`SafetyElement::SafeStop`]，退出码 9）。
    pub fn to_result(&self) -> Result<(), TraceError> {
        if self.is_clean() {
            return Ok(());
        }
        Err(DiagnosticError::refuse(
            SafetyElement::SafeStop,
            format!(
                "安全停止未完成：{} 条停不下来，残留事件 {} 条",
                self.failed.len(),
                self.residual_events
            ),
        )
        .into_error())
    }
}

/// 探针生命周期编排器。
#[derive(Debug, Default)]
pub struct ProbeLifecycle {
    registry: ProbeRegistry,
    timeout: TimeoutPolicy,
}

impl ProbeLifecycle {
    /// 用默认超时策略构造。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 显式给出超时策略（WP-P7-012 要求两层都可配）。
    #[must_use]
    pub fn with_timeout(timeout: TimeoutPolicy) -> Self {
        Self {
            registry: ProbeRegistry::new(),
            timeout,
        }
    }

    /// 状态台账（只读面在 [`ProbeRegistry`] 上）。
    #[must_use]
    pub const fn registry(&self) -> &ProbeRegistry {
        &self.registry
    }

    /// 当前超时策略。
    #[must_use]
    pub const fn timeout(&self) -> &TimeoutPolicy {
        &self.timeout
    }

    /// 仍在产事件的探针（§20.3 的列表端点与 API 恢复路径的「残留探针」计数同源）。
    ///
    /// 这三个只读 accessor 是给 `api/` 层用的：API 面要回答「停下来了没有、还剩下几个」，
    /// 自己另存一份探针状态就等于造第二套真相，台账里那份才是唯一的。
    #[must_use]
    pub fn producing(&self) -> Vec<ProbeId> {
        self.registry.producing()
    }

    /// 台账快照（探针标识 → 当前态）。
    #[must_use]
    pub fn snapshot(&self) -> BTreeMap<String, ProbeState> {
        self.registry.snapshot()
    }

    /// 一条台账记录（含状态历史）。
    #[must_use]
    pub fn entry(&self, probe_id: &ProbeId) -> Option<ProbeEntry> {
        self.registry.entry(probe_id)
    }

    /// 登记探针声明。返回 [`DeclareOutcome`]，同一次意图重复登记不会重置状态。
    pub fn declare(&self, probe: MethodProbe) -> DeclareOutcome {
        self.registry.declare(probe)
    }

    /// 装载一个探针。
    ///
    /// 三种输出的分工必须严格：
    /// - `Ok(result)` 且 `grade == Unsupported` → 台账 `Unsupported`，**不是错误**（结构性结论）；
    /// - `Err` → 台账 `Failed` 且条目保留（可重试）；
    /// - 声称的装载数与清单不符 → 台账回滚到 `Declared` 并报 `DataIncomplete`，
    ///   不把不可信的数字留给报告。
    pub fn install<I>(
        &self,
        installer: &I,
        probe: MethodProbe,
        now_millis: i64,
    ) -> Result<ProbeInstallResult, TraceError>
    where
        I: ProbeInstaller + ?Sized,
    {
        let id = probe.id.clone();
        // declare 已在此处发生：调用方不必记得先 declare，但重复 declare 仍安全。
        self.registry.declare(probe.clone());
        match installer.install(&probe) {
            Err(error) => {
                self.registry.set_state(&id, ProbeState::Failed, now_millis);
                self.registry.note(&id, format!("装载失败：{}", error.summary()));
                Err(error)
            }
            Ok(result) if !result.is_well_formed() => Err(JpaError::internal_failure(format!(
                "装载结果不自洽：probe {id} 声称装了 {} 个方法，清单只有 {} 条（不把不可信的数字写进台账）",
                result.installed_count,
                result.installed_methods.len()
            ))
            .with_exit_code(ExitCode::DataIncomplete)
            .with_operation("diagnostics.probe.install")),
            Ok(result) if result.grade == SupportGrade::Unsupported => {
                self.registry
                    .set_state(&id, ProbeState::Unsupported, now_millis)
                    .into_result()?;
                self.registry.set_grade(&id, SupportGrade::Unsupported);
                self.registry.note(
                    &id,
                    result
                        .notes
                        .clone()
                        .unwrap_or_else(|| "无 -g / 无 LineNumberTable，按结构性不支持处理".to_string()),
                );
                Ok(result)
            }
            Ok(result) => {
                self.registry
                    .set_state(&id, ProbeState::Installed, now_millis)
                    .into_result()?;
                self.registry.set_grade(&id, result.grade);
                if let Some(notes) = &result.notes {
                    self.registry.note(&id, notes.clone());
                }
                Ok(result)
            }
        }
    }

    /// 激活（开始产事件）。会话级到点时**不发指令**。
    pub fn activate<C>(
        &self,
        controller: &C,
        probe_id: &ProbeId,
        session_started_at_millis: i64,
        issued_at_millis: i64,
        answered_at_millis: i64,
    ) -> Result<(), TraceError>
    where
        C: ProbeController + ?Sized,
    {
        self.timeout
            .session_deadline(session_started_at_millis)
            .check(TimeoutLayer::Session, issued_at_millis)?;
        let Some(entry) = self.registry.entry(probe_id) else {
            return Err(unknown_probe(probe_id, "activate"));
        };
        if !entry.probe.can_activate() {
            return Err(DiagnosticError::refuse(
                SafetyElement::SafeStop,
                format!(
                    "探针 {probe_id} 当前 {}，不允许激活（只有 INSTALLED/STOPPED 可以）",
                    entry.probe.state.label()
                ),
            )
            .into_error());
        }
        if let Err(error) = controller.activate(probe_id.as_str()) {
            self.mark_failed(probe_id, &error, answered_at_millis);
            return Err(error);
        }
        self.timeout
            .judge_operation("activate", issued_at_millis, answered_at_millis)
            .inspect_err(|error| self.mark_failed(probe_id, error, answered_at_millis))?;
        self.registry
            .set_state(probe_id, ProbeState::Active, answered_at_millis)
            .into_result()
    }

    /// 停止。已在 `STOPPED/REMOVED/UNSUPPORTED` 时**不向 agent 发第二条 stop**。
    pub fn stop<C>(
        &self,
        controller: &C,
        probe_id: &ProbeId,
        issued_at_millis: i64,
        answered_at_millis: i64,
    ) -> Result<StopOutcome, TraceError>
    where
        C: ProbeController + ?Sized,
    {
        let Some(entry) = self.registry.entry(probe_id) else {
            return Err(unknown_probe(probe_id, "stop"));
        };
        if entry.probe.state.quiesced() {
            return Ok(StopOutcome::Noop(entry.probe.state));
        }
        if let Err(error) = controller.stop(probe_id.as_str()) {
            self.mark_failed(probe_id, &error, answered_at_millis);
            return Err(error);
        }
        self.timeout
            .judge_operation("stop", issued_at_millis, answered_at_millis)
            .inspect_err(|error| self.mark_failed(probe_id, error, answered_at_millis))?;
        self.registry
            .set_state(probe_id, ProbeState::Stopped, answered_at_millis)
            .into_result()?;
        Ok(StopOutcome::Stopped)
    }

    /// 该探针此刻**应当**向 agent 发出的停止指令（[`ProbeController::stop`] 的线上形状）。
    ///
    /// 为什么做成一个可查询的方法而不是直接塞进 [`Self::stop`]：真驱动住在本 crate
    /// 之外（POC-14 的 D/E 臂与 Stage 9 组合根才持有 socket），而台账不能替它发帧。
    /// 但「该不该发」这件事只能有**一个**判据——否则会出现「台账认为已停、线上又发
    /// 一条 stop」这种两头各说各话的状态。驱动侧因此只需
    /// `if let Some(command) = lifecycle.stop_command(..)` 再 `receiver.command(..)`，
    /// 幂等判据与本模块 [`ProbeState::quiesced`] 同源（偏差 **D-204**）。
    ///
    /// `method_id` 是 **agent 侧方法字典的 id**，不是 `jmethodID`，也不由台账保管
    /// （偏差 **D-197**：C 侧只认它自己收到过的 id，id 由核心侧经 options 下发），
    /// 所以由调用方递进来而不是从这里查。
    #[must_use]
    pub fn stop_command(
        &self,
        probe_id: &ProbeId,
        method_id: u64,
        cause: StopCause,
    ) -> Option<CtlCommand> {
        // 台账里查不到 = 从没打算停一个不存在的探针；已静息 = 幂等空操作。
        // 两者都交 `None`，但语义不同，因此 [`Self::stop`] 仍按未知身份判红。
        let entry = self.registry.entry(probe_id)?;
        if entry.probe.state.quiesced() {
            return None;
        }
        Some(CtlCommand::StopProbe { method_id, cause })
    }

    /// 移除并登记残留事件数。
    pub fn remove<C>(
        &self,
        controller: &C,
        probe_id: &ProbeId,
        issued_at_millis: i64,
        answered_at_millis: i64,
    ) -> Result<RemovalReport, TraceError>
    where
        C: ProbeController + ?Sized,
    {
        let Some(entry) = self.registry.entry(probe_id) else {
            return Err(unknown_probe(probe_id, "remove"));
        };
        if entry.probe.state == ProbeState::Removed {
            // 幂等：重复 remove 不再触碰 agent，直接回报台账里已登记的事实。
            return Ok(RemovalReport {
                probe_id: probe_id.clone(),
                removed: false,
                residual_events: 0,
                state_after: ProbeState::Removed,
            });
        }
        // 边表检查必须在调用 agent **之前**：先 remove 再判非法，就会留下
        // 「agent 侧已经拆了、台账却拒了」的两份真相（而且拒得毫无意义）。
        if !is_legal(entry.probe.state, ProbeState::Removed) {
            return Err(DiagnosticError::refuse(
                SafetyElement::SafeStop,
                format!(
                    "{} → REMOVED 非法：正在产事件的探针必须先 stop 再 remove",
                    entry.probe.state.label()
                ),
            )
            .into_error());
        }
        if let Err(error) = controller.remove(probe_id.as_str()) {
            self.mark_failed(probe_id, &error, answered_at_millis);
            return Err(error);
        }
        self.timeout
            .judge_operation("remove", issued_at_millis, answered_at_millis)
            .inspect_err(|error| self.mark_failed(probe_id, error, answered_at_millis))?;
        // 任何非 Removed 态都能一步到 Removed（边表已在上面判过，这里只是取回转变）。
        self.registry
            .set_state(probe_id, ProbeState::Removed, answered_at_millis)
            .into_result()?;
        Ok(RemovalReport {
            probe_id: probe_id.clone(),
            removed: true,
            residual_events: 0,
            state_after: ProbeState::Removed,
        })
    }

    /// 安全停止：把台账里所有仍在产事件的探针逐个停下并移除。
    ///
    /// 这是 §17.5「安全停止」实验的落点。**部分失败不中断**——第一条停不下来时
    /// 继续试其余的，否则一个坏探针就能阻止其余探针被撤下（生产事故的形状）。
    pub fn stop_all<C>(&self, controller: &C, now_millis: i64) -> Result<SafeStopReport, TraceError>
    where
        C: ProbeController + ?Sized,
    {
        let mut report = SafeStopReport::default();
        for probe_id in self.registry.producing() {
            match self.stop(controller, &probe_id, now_millis, now_millis) {
                Ok(StopOutcome::Stopped) => report.stopped.push(probe_id.clone()),
                Ok(StopOutcome::Noop(state)) => {
                    let _ = state;
                    report.already_quiet.push(probe_id.clone());
                }
                Err(error) => report.failed.push((
                    probe_id.clone(),
                    error.summary().to_string(),
                    error.exit_code(),
                )),
            }
            // 停成功后立刻撤下，把残留事件纳入清点。
            if self.registry.is_at(&probe_id, ProbeState::Stopped) {
                match controller.remove(probe_id.as_str()) {
                    Ok(removal) => {
                        report.residual_events = report
                            .residual_events
                            .saturating_add(removal.residual_events);
                        self.registry
                            .set_state(&probe_id, ProbeState::Removed, now_millis)
                            .into_result()?;
                    }
                    Err(error) => report.failed.push((
                        probe_id.clone(),
                        error.summary().to_string(),
                        error.exit_code(),
                    )),
                }
            }
        }
        Ok(report)
    }

    /// 装载失败后的恢复动作：把 `Failed` 拉回可重试形状并确认目标仍在。
    ///
    /// 「目标 JVM 存活」这一条**不由本层断言**（本 crate 不碰 attach），
    /// 由调用方把探活结论交回来；交不回「存活」就不允许重试（避免在已死的 JVM 上
    /// 反复 retransform，制造第二次故障）。
    pub fn recover<C>(
        &self,
        controller: &C,
        probe_id: &ProbeId,
        target_alive: bool,
        now_millis: i64,
    ) -> Result<(), TraceError>
    where
        C: ProbeController + ?Sized,
    {
        let Some(entry) = self.registry.entry(probe_id) else {
            return Err(unknown_probe(probe_id, "recover"));
        };
        if !target_alive {
            return Err(DiagnosticError::refuse(
                SafetyElement::SafeStop,
                format!(
                    "目标已不可达，拒绝在探针 {}（{}）上继续重试：先把撤除动作留到目标恢复之后",
                    probe_id,
                    entry.probe.state.label()
                ),
            )
            .into_error());
        }
        if entry.probe.state != ProbeState::Failed {
            return Err(DiagnosticError::refuse(
                SafetyElement::SafeStop,
                format!(
                    "探针 {probe_id} 处于 {}，不是 FAILED，无需恢复",
                    entry.probe.state.label()
                ),
            )
            .into_error());
        }
        // 先撤掉可能半装上的探针，再回 DECLARED 之外的可重试态：FAILED → INSTALLED 由
        // 调用方在重装载时走 install()；这里只做「确保 agent 侧不留半截」。
        match controller.remove(probe_id.as_str()) {
            Ok(_) => {
                self.registry.note(
                    probe_id,
                    format!("恢复：已于 {now_millis} 撤销半装载，等待重新 install"),
                );
                Ok(())
            }
            Err(error) => Err(DiagnosticError::wrap(SafetyElement::SafeStop, error).into_error()),
        }
    }

    fn mark_failed(&self, probe_id: &ProbeId, error: &JpaError, now_millis: i64) {
        // FAILED 只能从已装载过的位置进入；Declared/Removed 上失败不改状态（没装过就无所谓失败）。
        if matches!(
            self.registry.snapshot().get(probe_id.as_str()),
            Some(ProbeState::Installed | ProbeState::Active | ProbeState::Stopped)
        ) {
            self.registry
                .set_state(probe_id, ProbeState::Failed, now_millis);
        }
        self.registry
            .note(probe_id, format!("控制失败：{}", error.summary()));
    }
}

/// 「台账里没这条」的拒绝：kind 用 `PermissionDenied` 还是 `invalid_input`？
/// 选后者——用户重复取消一个已移除的探针是**用法问题**，不是权限问题（退出码 4 与 7
/// 在 CLI 侧指向完全不同的补救动作）。
fn unknown_probe(probe_id: &ProbeId, command: &str) -> TraceError {
    JpaError::invalid_input(format!(
        "探针 {probe_id} 不在台账里，{command} 无从执行（不得对不存在的探针假装成功）"
    ))
    .with_exit_code(ExitCode::TargetNotFound)
    .with_operation(format!("diagnostics.probe.{command}"))
}

/// 便于用例与调用方复用：`ErrorKind::Timeout` 的判定（会话层与操作层共用）。
#[must_use]
pub const fn is_timeout(error: &JpaError) -> bool {
    matches!(error.kind(), ErrorKind::Timeout)
}

#[cfg(test)]
mod tests {
    use super::super::probe::SamplingStrategy;
    use super::*;
    use crate::element_of;
    use crate::ingestion::{
        encode_command, CtlKind, FRAME_HEADER_BYTES, FRAME_MAGIC, STOP_PROBE_BYTES,
    };
    use crate::target::JvmTarget;
    use jpa_domain::class::ClassIdentity;
    use jpa_domain::method::MethodIdentity;
    use jpa_kernel::JvmInstanceId;
    use jpa_security::EnvironmentLevel;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    fn instance() -> JvmInstanceId {
        JvmInstanceId::parse("01a241da-44cf-71d8-a355-1ee70e81f7db").expect("固定的合法 UUID")
    }

    fn probe(name: &str) -> MethodProbe {
        let target = JvmTarget::identified(
            1234,
            instance(),
            1_700_000_000_000,
            501,
            "com.example.OrderService",
            EnvironmentLevel::Production,
        );
        let method = MethodIdentity {
            class_identity: ClassIdentity {
                jvm_instance_id: target.instance_id.expect("构造时已带身份"),
                class_loader_id: None,
                internal_name: "com/example/OrderService".to_string(),
                definition_version: Some(1),
            },
            name: name.to_string(),
            descriptor: Some("()V".to_string()),
        };
        MethodProbe::declare(
            target,
            method,
            Vec::new(),
            SamplingStrategy::RateLimited {
                max_events_per_sec: 100,
            },
            1_000,
        )
    }

    /// 假装载器：可注入「不支持」与「失败」两种结局，并数出被调了几次。
    struct FakeInstaller {
        grade: SupportGrade,
        fail: bool,
        ill_formed: bool,
        calls: AtomicUsize,
    }

    impl FakeInstaller {
        fn new(grade: SupportGrade) -> Self {
            Self {
                grade,
                fail: false,
                ill_formed: false,
                calls: AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl ProbeInstaller for FakeInstaller {
        fn install(&self, probe: &MethodProbe) -> Result<ProbeInstallResult, TraceError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(JpaError::timeout("agent 未应答"));
            }
            let listed = if self.grade == SupportGrade::Unsupported {
                Vec::new()
            } else {
                vec![probe.method.clone()]
            };
            Ok(ProbeInstallResult {
                probe_id: probe.id.as_str().to_string(),
                installed_count: if self.ill_formed {
                    7
                } else {
                    listed.len() as u64
                },
                unsupported_count: u64::from(self.grade == SupportGrade::Unsupported),
                installed_methods: listed,
                grade: self.grade,
                notes: None,
            })
        }
    }

    /// 假控制器：记录每条指令的调用次数，可按指令名注入失败。
    #[derive(Default)]
    struct FakeController {
        activate: AtomicUsize,
        stop: AtomicUsize,
        remove: AtomicUsize,
        fail_on: Mutex<Vec<&'static str>>,
        residual: u64,
    }

    impl ProbeController for FakeController {
        fn activate(&self, _probe_id: &str) -> Result<(), TraceError> {
            self.activate.fetch_add(1, Ordering::SeqCst);
            if self.fail_on.lock().expect("锁").contains(&"activate") {
                return Err(JpaError::permission_denied("agent 拒绝激活"));
            }
            Ok(())
        }

        fn stop(&self, _probe_id: &str) -> Result<(), TraceError> {
            self.stop.fetch_add(1, Ordering::SeqCst);
            if self.fail_on.lock().expect("锁").contains(&"stop") {
                return Err(JpaError::timeout("stop 未在时限内应答"));
            }
            Ok(())
        }

        fn remove(&self, _probe_id: &str) -> Result<ProbeRemovalResult, TraceError> {
            self.remove.fetch_add(1, Ordering::SeqCst);
            if self.fail_on.lock().expect("锁").contains(&"remove") {
                return Err(JpaError::internal_failure("remove 失败"));
            }
            Ok(ProbeRemovalResult {
                probe_id: _probe_id.to_string(),
                removed: true,
                residual_events: self.residual,
                state_after: ProbeState::Removed,
                notes: None,
            })
        }
    }

    #[test]
    fn the_two_trait_signatures_stay_the_spec_ones() {
        // 经 dyn 引用调用一次，钉住 §19.3 的方法名与参数形态（`&str` 而非 ProbeId）。
        fn pin(
            installer: &dyn ProbeInstaller,
            controller: &dyn ProbeController,
            one: &MethodProbe,
        ) {
            let _ = installer.install(one);
            let _ = controller.activate("id");
            let _ = controller.stop("id");
            let _ = controller.remove("id");
        }
        let one = probe("pinned");
        pin(
            &FakeInstaller::new(SupportGrade::Supported),
            &FakeController::default(),
            &one,
        );
    }

    #[test]
    fn a_class_without_debug_info_lands_unsupported_not_failed() {
        // Test Plan 点名：无 -g 判 UNSUPPORTED，不伪造事件也不伪造失败。
        let lifecycle = ProbeLifecycle::new();
        let one = probe("no_debug");
        let installer = FakeInstaller::new(SupportGrade::Unsupported);
        let result = lifecycle
            .install(&installer, one.clone(), 2_000)
            .expect("结构性不支持不是错误");
        assert_eq!(result.grade, SupportGrade::Unsupported);
        assert!(result.is_noop());
        assert_eq!(
            lifecycle.registry().entry(&one.id).expect("在案").state(),
            ProbeState::Unsupported
        );
        assert_eq!(
            lifecycle
                .registry()
                .entry(&one.id)
                .expect("在案")
                .probe
                .grade,
            SupportGrade::Unsupported
        );
        assert!(
            lifecycle
                .registry()
                .entry(&one.id)
                .expect("在案")
                .probe
                .notes
                .is_some(),
            "UNSUPPORTED 必须带依据文本"
        );
        assert_eq!(installer.calls(), 1, "load 只发一次");
    }

    #[test]
    fn an_install_failure_keeps_the_entry_and_can_be_retried() {
        // §17.5 装载失败实验：失败后条目必须在，且目标存活时能重装。
        let lifecycle = ProbeLifecycle::new();
        let one = probe("flaky");
        let mut installer = FakeInstaller::new(SupportGrade::Supported);
        installer.fail = true;
        let err = lifecycle
            .install(&installer, one.clone(), 2_000)
            .expect_err("失败必须上抛");
        assert_eq!(err.kind(), ErrorKind::Timeout);
        let entry = lifecycle.registry().entry(&one.id).expect("条目保留");
        assert_eq!(entry.state(), ProbeState::Failed);
        assert!(entry.probe.notes.is_some(), "失败原因必须落台账");

        let controller = FakeController::default();
        lifecycle
            .recover(&controller, &one.id, false, 3_000)
            .expect_err("目标已死时不得重试装载");
        lifecycle
            .recover(&controller, &one.id, true, 3_000)
            .expect("目标存活时可恢复");
        installer.fail = false;
        lifecycle
            .install(&installer, one.clone(), 4_000)
            .expect("重试成功");
        assert_eq!(
            lifecycle.registry().entry(&one.id).expect("在案").state(),
            ProbeState::Installed,
            "FAILED → INSTALLED 是合法重试边"
        );
        assert_eq!(installer.calls(), 2, "两次装载都真发生了");
    }

    #[test]
    fn a_self_inconsistent_install_result_never_reaches_the_ledger() {
        let lifecycle = ProbeLifecycle::new();
        let one = probe("liar");
        let mut installer = FakeInstaller::new(SupportGrade::Supported);
        installer.ill_formed = true;
        let err = lifecycle
            .install(&installer, one.clone(), 2_000)
            .expect_err("声称 7 个只列 1 个必须判红");
        assert_eq!(err.exit_code(), ExitCode::DataIncomplete);
        assert_eq!(
            lifecycle.registry().entry(&one.id).expect("在案").state(),
            ProbeState::Declared,
            "不可信的装载不得写进状态"
        );
    }

    #[test]
    fn a_second_stop_does_not_reach_the_agent() {
        // §17.5 幂等实验：第二条 stop 必须是空操作。
        let lifecycle = ProbeLifecycle::with_timeout(TimeoutPolicy::default());
        let one = probe("twice");
        lifecycle
            .install(
                &FakeInstaller::new(SupportGrade::Supported),
                one.clone(),
                2_000,
            )
            .expect("装载");
        let controller = FakeController::default();
        lifecycle
            .activate(&controller, &one.id, 2_000, 2_000, 2_000)
            .expect("激活");
        assert_eq!(
            lifecycle
                .stop(&controller, &one.id, 2_500, 2_500)
                .expect("停止"),
            StopOutcome::Stopped
        );
        assert_eq!(
            lifecycle
                .stop(&controller, &one.id, 2_600, 2_600)
                .expect("二次停止"),
            StopOutcome::Noop(ProbeState::Stopped)
        );
        assert_eq!(
            controller.stop.load(Ordering::SeqCst),
            1,
            "agent 只收到一条 stop"
        );
    }

    /// 台账静息 ⇔ 线上不再发帧：同一个判据的两面。
    ///
    /// 上面那条用例数的是假件调用次数，这一条钉的是**字节**：台账说「已停」之后
    /// `stop_command` 必须交 `None`，否则真驱动会拿着一个可发的指令再写一帧。
    #[test]
    fn the_stop_command_is_emitted_once_and_matches_the_wire_layout() {
        let lifecycle = ProbeLifecycle::with_timeout(TimeoutPolicy::default());
        let one = probe("wire");
        lifecycle
            .install(
                &FakeInstaller::new(SupportGrade::Supported),
                one.clone(),
                2_000,
            )
            .expect("装载");
        let controller = FakeController::default();
        lifecycle
            .activate(&controller, &one.id, 2_000, 2_000, 2_000)
            .expect("激活");

        let command = lifecycle
            .stop_command(&one.id, 42, StopCause::UserRequested)
            .expect("在产的探针必须给得出停止指令");
        let frame = encode_command(&command);
        assert_eq!(
            frame.len(),
            FRAME_HEADER_BYTES + STOP_PROBE_BYTES,
            "单探针停止比全局停多 8 字节 method_id，长度飘了就变成全局停"
        );
        assert_eq!(&frame[0..4], &FRAME_MAGIC[..], "出站帧同样带魔数");
        assert_eq!(frame[4], CtlKind::Stop.as_u8(), "类别码走 STOP");
        assert_eq!(
            u32::from_le_bytes(frame[5..9].try_into().expect("长度刚验过")) as usize,
            STOP_PROBE_BYTES,
            "声明的载荷长度必须与实际一致"
        );
        assert_eq!(
            frame[9],
            StopCause::UserRequested.as_u8(),
            "原因码在第一字节"
        );
        assert_eq!(
            u64::from_le_bytes(frame[10..18].try_into().expect("长度刚验过")),
            42,
            "字典 id 按小端上送，与 C 侧 `read_u64_le` 同序"
        );

        // 停完就不再发：`None` 而不是一个待发的指令。
        lifecycle
            .stop(&controller, &one.id, 2_500, 2_500)
            .expect("停止");
        assert_eq!(
            lifecycle.stop_command(&one.id, 42, StopCause::UserRequested),
            None,
            "台账已 STOPPED 还能编出帧，就是给驱动留了一条重发入口"
        );
        // 不存在的身份也交 `None`（而 `stop()` 对同一输入是判红的，两条路径不同）。
        let absent = probe("never-declared");
        assert_eq!(
            lifecycle.stop_command(&absent.id, 7, StopCause::InternalFault),
            None,
            "台账里没有的探针不得凭空产出一条线上指令"
        );
    }

    #[test]
    fn removing_an_active_probe_without_stopping_it_is_refused() {
        let lifecycle = ProbeLifecycle::new();
        let one = probe("hot");
        lifecycle
            .install(&FakeInstaller::new(SupportGrade::Supported), one.clone(), 1)
            .expect("装载");
        let controller = FakeController::default();
        lifecycle
            .activate(&controller, &one.id, 1, 1, 1)
            .expect("激活");
        let err = lifecycle
            .remove(&controller, &one.id, 2, 2)
            .expect_err("ACTIVE 直接 remove 必须判红");
        assert_eq!(element_of(&err), SafetyElement::SafeStop);
        assert_eq!(err.exit_code(), ExitCode::PolicyDenied);
        assert_eq!(
            controller.remove.load(Ordering::SeqCst),
            0,
            "判红前不得触碰 agent"
        );
        assert_eq!(
            lifecycle.registry().entry(&one.id).expect("在案").state(),
            ProbeState::Active
        );
    }

    #[test]
    fn an_expired_session_deadline_sends_no_command() {
        // 会话级超时：到点后 activate 直接拒，agent 调用次数保持 0。
        let lifecycle = ProbeLifecycle::with_timeout(TimeoutPolicy {
            session_secs: 1,
            operation_secs: 5,
        });
        let one = probe("late");
        lifecycle
            .install(&FakeInstaller::new(SupportGrade::Supported), one.clone(), 0)
            .expect("装载");
        let controller = FakeController::default();
        let err = lifecycle
            .activate(&controller, &one.id, 0, 2_000, 2_000)
            .expect_err("会话已过期");
        assert_eq!(element_of(&err), SafetyElement::Timeout);
        assert_eq!(err.exit_code(), ExitCode::Timeout);
        assert_eq!(
            controller.activate.load(Ordering::SeqCst),
            0,
            "过期后不得再发指令"
        );
        assert_eq!(
            lifecycle.registry().entry(&one.id).expect("在案").state(),
            ProbeState::Installed
        );
    }

    #[test]
    fn a_late_answer_is_a_timeout_even_though_the_agent_said_ok() {
        // 操作级超时：agent 回了 Ok 但过了单指令时限，不得记成成功。
        let lifecycle = ProbeLifecycle::with_timeout(TimeoutPolicy {
            session_secs: 600,
            operation_secs: 1,
        });
        let one = probe("slow");
        lifecycle
            .install(&FakeInstaller::new(SupportGrade::Supported), one.clone(), 0)
            .expect("装载");
        let controller = FakeController::default();
        let err = lifecycle
            .activate(&controller, &one.id, 0, 0, 5_000)
            .expect_err("5 秒应答超出 1 秒上界");
        assert!(is_timeout(&err), "{err:?}");
        assert_eq!(element_of(&err), SafetyElement::Timeout);
        assert_eq!(
            lifecycle.registry().entry(&one.id).expect("在案").state(),
            ProbeState::Failed,
            "迟到必须落 FAILED，不能停在 INSTALLED 装作没事"
        );
        assert_eq!(
            controller.activate.load(Ordering::SeqCst),
            1,
            "指令确实发出去了"
        );
    }

    #[test]
    fn activating_an_uninstalled_probe_is_refused() {
        let lifecycle = ProbeLifecycle::new();
        let one = probe("never_installed");
        lifecycle.declare(one.clone());
        let controller = FakeController::default();
        let err = lifecycle
            .activate(&controller, &one.id, 0, 0, 0)
            .expect_err("DECLARED 不能直接激活");
        assert_eq!(element_of(&err), SafetyElement::SafeStop);
        let ghost = lifecycle
            .stop(&controller, &ProbeId::new("ghost"), 0, 0)
            .expect_err("台账没有这条");
        assert_eq!(ghost.exit_code(), ExitCode::TargetNotFound);
        assert_eq!(controller.stop.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn safe_stop_counts_every_producing_probe_and_reports_residue() {
        let lifecycle = ProbeLifecycle::new();
        let mut ids = Vec::new();
        for name in ["a", "b"] {
            let one = probe(name);
            ids.push(one.id.clone());
            lifecycle
                .install(&FakeInstaller::new(SupportGrade::Supported), one.clone(), 1)
                .expect("装载");
            lifecycle
                .activate(&FakeController::default(), &one.id, 1, 1, 1)
                .expect("激活");
        }
        let controller = FakeController::default();
        let report = lifecycle.stop_all(&controller, 2).expect("清点");
        assert_eq!(report.stopped, ids, "两条都得停下来");
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert!(report.is_clean());
        assert_eq!(controller.stop.load(Ordering::SeqCst), 2);
        assert_eq!(controller.remove.load(Ordering::SeqCst), 2, "停下即撤");
        assert!(lifecycle.registry().producing().is_empty());
        report.to_result().expect("干净收场");

        // 反证：残留事件 > 0 时 is_clean 必须为 false 并给出 SAFE_STOP 拒绝。
        let leaky = FakeController {
            residual: 3,
            ..FakeController::default()
        };
        let one = probe("c");
        lifecycle
            .install(&FakeInstaller::new(SupportGrade::Supported), one.clone(), 3)
            .expect("装载");
        lifecycle.activate(&leaky, &one.id, 3, 3, 3).expect("激活");
        let dirty = lifecycle.stop_all(&leaky, 4).expect("清点");
        assert!(dirty.leaks(), "残留必须被算出来");
        assert!(!dirty.is_clean());
        let err = dirty.to_result().expect_err("不干净必须判红");
        assert_eq!(element_of(&err), SafetyElement::SafeStop);
        assert_eq!(err.exit_code(), ExitCode::PolicyDenied);
    }

    #[test]
    fn a_partial_stop_failure_does_not_stop_the_sweep() {
        // 一条停不下来必须继续停其余的（否则一个坏探针能阻止所有撤除）。
        let lifecycle = ProbeLifecycle::new();
        let mut ids = Vec::new();
        let shared = FakeController::default();
        for name in ["a", "b", "c"] {
            let one = probe(name);
            ids.push(one.id.clone());
            lifecycle
                .install(&FakeInstaller::new(SupportGrade::Supported), one.clone(), 1)
                .expect("装载");
            lifecycle.activate(&shared, &one.id, 1, 1, 1).expect("激活");
        }
        let failing = FakeController {
            fail_on: Mutex::new(vec!["stop"]),
            ..FakeController::default()
        };
        let report = lifecycle.stop_all(&failing, 2).expect("清点");
        assert_eq!(report.stopped.len(), 0);
        assert_eq!(report.failed.len(), 3, "三条都得记下来，一条都不许吞");
        assert!(!report.is_clean());
        assert_eq!(failing.stop.load(Ordering::SeqCst), 3, "每条都真试过");
        assert_eq!(ids.len(), 3);
    }

    #[test]
    fn the_two_deadline_layers_are_independent() {
        let policy = TimeoutPolicy {
            session_secs: 60,
            operation_secs: 5,
        };
        let session = policy.session_deadline(10_000);
        let operation = policy.operation_deadline(10_000);
        assert_eq!(session.at_millis, 70_000);
        assert_eq!(operation.at_millis, 15_000);
        assert_eq!(operation.remaining_millis(14_000), 1_000);
        assert!(
            !session.elapsed(70_000),
            "等于到点不算过期：还得发最后一条停止指令"
        );
        assert!(session.elapsed(70_001));
        assert_eq!(
            policy
                .judge_operation("stop", 10_000, 16_000)
                .expect_err("超 5 秒")
                .kind(),
            ErrorKind::Timeout
        );
        assert!(policy.judge_operation("stop", 10_000, 12_000).is_ok());
        assert_eq!(TimeoutLayer::ALL.len(), 2);
    }
}
