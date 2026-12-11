//! 会话生命周期：状态机转移表、`request_id` **幂等台账**与**六径取消**
//! （计划 §Stage 3；`JPA-03-004 §4.3/§4.4`、`JPA-05-001 §7.5/§7.6`）。
//!
//! # 与 `contract.rs` 的分界（这条线是刻意的，不是历史巧合）
//!
//! | 事实住在哪 | 理由 |
//! |---|---|
//! | [`SessionState`] 的 13 个**状态**与标签 | `contract.rs`——它是 §4.3 词表的落点，也是落库那一列的取值域 |
//! | 状态之间的**转移边** | 本模块——边不是词表的一部分，规范 §4.3 给的是一张图而不是一个枚举 |
//! | 幂等台账与取消判定 | 本模块——`JPA-05-001 §7.5/§7.6` 是行为要求，不是数据结构字段 |
//!
//! 把转移表放进 `contract.rs` 会让「类型定义」与「行为约束」混在一个文件里，而四个
//! collector 只需要前者；反过来把状态枚举搬到这里，`storage` 侧的落库映射就要依赖
//! `lifecycle`。**类型在 contract，语义在 lifecycle**。
//!
//! # 计划写「取消三径」，规范列六条——采六条（入口文档 **D-130**）
//!
//! 计划 §Stage 3 原文是「取消三径（用户 / 超时 / 预算触发）」，而 `JPA-05-001 §7.6`
//! 逐条列了六项：用户取消、超时自动取消、资源预算触发取消、**JVM 身份变化取消**、
//! **安全策略触发取消**、**采集器异常取消**。§7.6 的措辞是「必须支持」。
//!
//! 裁定的依据不是「哪个字多」，而是这三径之外的三条**在 P7 里必然发生**：
//! `contract::PollOutcome::IdentityChanged` 已经在协议层造出来了（不打断就变成
//! 继续采一个已经换掉的 JVM），`BridgeProcess` 崩溃就是「采集器异常」，
//! `security` 侧的 `EmergencyStopRules` 就是「安全策略触发」。少实现一条，
//! 那件事就没有出口，只能被塞进 `Failed` —— 而 §16.4 的表正是要求它们各是一行。
//!
//! 落成 [`CancelReason`] 七值（六径 + `Unknown` 兜底）到 [`SessionState`] 的**纯函数
//! 投影** [`terminal_state_of`]。投影而不是第二套枚举：`domain::diagnostic::CancelReason`
//! 在 Stage 2 已定稿并进了 `enum_cardinality`，此处再生成一个「取消原因」就是第二套事实。
//!
//! # 三条不弯的口径
//!
//! 1. **不能跳过 detach 宣布成功**（[`allowed`] 里 `Executing → Completed` 不在表内）。
//!    §4.4 第 6 条要求「detach 失败不得伪装成成功」，其逆否就是：没走 detach 就没有
//!    「detach 失败」这个证据位，此时的 `Completed` 是一句没有依据的话。
//! 2. **同 `request_id` 重放不得产生两份产物**（`JPA-05-001 §7.5`）。落点是
//!    [`SessionLedger`]：`InFlight` 与 `Done` 都交回**原会话身份**，产物只在
//!    [`SessionLedger::record_artifact`] 处登记一次，第二次登记返回 `false`。
//! 3. **幂等键碰撞不是幂等**（[`RequestFingerprint`]）。同一个 `request_id` 配不同
//!    的目标或产物种类 ⇒ 判 [`LedgerDecision::Conflict`] 并拒，**不是**把第二次请求
//!    当成第一次的重放。把碰撞读成幂等，就等于允许一次 heap dump 冒充一次 thread dump。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use jpa_domain::diagnostic::CancelReason;
use jpa_domain::ids::CollectionSessionId;
use jpa_kernel::{JpaError, Timestamp};

use crate::contract::{
    ArtifactKind, CollectionRequest, CollectionScope, CollectionSession, SessionError, SessionState,
};

// ───────────────────────────── 转移表 ─────────────────────────────

/// 每个状态的出边。**逐一点名，不用「非终态都能到 X」的规则**。
///
/// 用规则（例如「任何非终态都可以到 `Failed`」）写得出一张更短的表，但它会悄悄
/// 允许 `Detaching → Failed`——那时候采集已经完成、失败只能发生在断开上，
/// 正确的结论是 `DetachFailed` 而不是 `Failed`（两者的处置动作不同：后者要重试，
/// 前者要查句柄泄漏）。表长一点换来的是「哪条边存在」这个决定被写明过。
const TRANSITIONS: [(SessionState, &[SessionState]); 13] = [
    (
        SessionState::Created,
        &[
            SessionState::Validating,
            SessionState::Rejected,
            SessionState::Cancelled,
            SessionState::Failed,
        ],
    ),
    (
        SessionState::Validating,
        &[
            SessionState::Attaching,
            SessionState::Rejected,
            SessionState::Cancelled,
            SessionState::Timeout,
            // §7.6 第 4 条「JVM 身份变化」最常在二次校验时被发现：PID 还在但
            // 已经不是原来那个 JVM（或进程已经没了），此时结论是 TargetExited
            // 而不是 Failed——重试没有意义，重新寻址才有。
            SessionState::TargetExited,
            SessionState::Failed,
        ],
    ),
    (
        SessionState::Attaching,
        &[
            SessionState::Attached,
            SessionState::TargetExited,
            SessionState::Rejected,
            SessionState::Cancelled,
            SessionState::Timeout,
            SessionState::Failed,
        ],
    ),
    (
        SessionState::Attached,
        &[
            SessionState::Executing,
            SessionState::Detaching,
            SessionState::TargetExited,
            SessionState::Cancelled,
            SessionState::Timeout,
            // attach 成功不等于准入通过：`EmergencyStopRules` 与预算都能在
            // 「已连上、还没采」这一刻掐停，那时一个字节都没采到，
            // 记成 Failed 会让重试逻辑误判为「采集出错要换参数」。
            SessionState::Rejected,
            SessionState::Failed,
        ],
    ),
    (
        SessionState::Executing,
        &[
            SessionState::Detaching,
            SessionState::TargetExited,
            SessionState::Cancelled,
            SessionState::Timeout,
            // §7.6 第 3/5 条（预算、安全策略）在采集中途触发时必须到得了 Rejected，
            // 否则 `terminal_state_of` 的投影在此处无路可走（用例
            // `all_six_cancellation_paths_reach_a_distinct_verdict` 钉这条）。
            SessionState::Rejected,
            SessionState::Failed,
        ],
    ),
    // 已经在断开：只剩两种结论，且都不是取消（见 `cancel` 的 TooLate 分支）。
    (
        SessionState::Detaching,
        &[SessionState::Completed, SessionState::DetachFailed],
    ),
    (SessionState::Completed, &[]),
    (SessionState::Rejected, &[]),
    (SessionState::Failed, &[]),
    (SessionState::Timeout, &[]),
    (SessionState::TargetExited, &[]),
    (SessionState::Cancelled, &[]),
    (SessionState::DetachFailed, &[]),
];

/// 状态机本体（无状态，故为单元类型；放在这里只是为了给 [`allowed`] 一个归属）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionMachine;

impl SessionMachine {
    /// 全部状态（等于 [`SessionState::ALL`]，提供这里的入口是为了让门禁能断
    /// 「转移表覆盖了所有状态」而不是「转移表看起来挺全」）。
    pub const STATES: [SessionState; 13] = SessionState::ALL;

    /// 一次转移是否合法。
    #[must_use]
    pub fn allowed(from: SessionState, to: SessionState) -> bool {
        allowed(from, to)
    }

    /// 某状态的出边。
    #[must_use]
    pub fn legal_targets(from: SessionState) -> &'static [SessionState] {
        legal_targets(from)
    }

    /// 表内所有边的条数（用例 `transition_table_covers_every_state_and_matches_terminals`
    /// 用它钉住「加一条边必须同时加一条断言」；31 = 正常链 5 + 各态异常出口）。
    #[must_use]
    pub fn edge_count() -> usize {
        TRANSITIONS.iter().map(|(_, targets)| targets.len()).sum()
    }
}

/// 一次转移是否合法。
#[must_use]
pub fn allowed(from: SessionState, to: SessionState) -> bool {
    legal_targets(from).contains(&to)
}

/// 某状态的出边（终态为空片）。
#[must_use]
pub fn legal_targets(from: SessionState) -> &'static [SessionState] {
    TRANSITIONS
        .iter()
        .find(|(state, _)| *state == from)
        .map(|(_, targets)| *targets)
        .unwrap_or(&[])
}

/// 非法转移的统一错误（`InvalidInput`：这是调用方的时序错误，不是运行时故障）。
fn illegal_transition(from: SessionState, to: SessionState) -> JpaError {
    JpaError::invalid_input(format!(
        "会话状态不允许从 {} 转到 {}（合法目标：{}）",
        from.label(),
        to.label(),
        if legal_targets(from).is_empty() {
            "无（终态）".to_owned()
        } else {
            legal_targets(from)
                .iter()
                .map(|state| state.label())
                .collect::<Vec<_>>()
                .join(", ")
        }
    ))
    .with_module("jpa-collector-core::lifecycle")
    .with_operation("advance")
    .with_diagnostic("from", from.label())
    .with_diagnostic("to", to.label())
}

/// 推进一个会话到下一状态（唯一的写字段入口）。
///
/// 只有这一处会写 `state` 与 `ended_at`：把两件事绑在一起是必须的，因为
/// [`CollectionSession::is_well_formed`] 判定的就是「终态必须有 `ended_at`」。
/// 若允许调用方自己 `session.state = ...`，那第四条自洽规则就只能靠自觉。
pub fn advance(
    session: &mut CollectionSession,
    to: SessionState,
    now: Timestamp,
) -> Result<(), JpaError> {
    if !allowed(session.state, to) {
        return Err(illegal_transition(session.state, to));
    }
    session.state = to;
    if to.is_terminal() {
        session.ended_at = Some(now);
    }
    Ok(())
}

/// 正常收尾：填结果并走 `Detaching → Completed`。
///
/// 拆成两步（`detach` 再 `complete`）而不是一个 `finish`：真实的桥是先发 detach 帧、
/// 再等 detach 回执，中间失败就是 `DetachFailed`。一步到位的 `finish` 会让
/// §4.4 第 6 条那个状态永远没有出生机会。
pub fn detach(session: &mut CollectionSession, now: Timestamp) -> Result<(), JpaError> {
    advance(session, SessionState::Detaching, now)
}

/// detach 成功 ⇒ `Completed`（必须带结果，否则 [`CollectionSession::is_well_formed`] 判违规）。
pub fn complete(
    session: &mut CollectionSession,
    result: crate::contract::CollectionResult,
    now: Timestamp,
) -> Result<(), JpaError> {
    session.result = Some(result);
    advance(session, SessionState::Completed, now)
}

/// detach 失败 ⇒ `DetachFailed` + 必须记录错误（§4.4 第 6 条）。
pub fn detach_failed(
    session: &mut CollectionSession,
    error: SessionError,
    now: Timestamp,
) -> Result<(), JpaError> {
    session.error = Some(error);
    advance(session, SessionState::DetachFailed, now)
}

/// 非取消类的异常收尾（失败 / 超时 / 目标退出 / 被拒）。
pub fn terminate(
    session: &mut CollectionSession,
    to: SessionState,
    error: Option<SessionError>,
    now: Timestamp,
) -> Result<(), JpaError> {
    if !matches!(
        to,
        SessionState::Failed
            | SessionState::Timeout
            | SessionState::TargetExited
            | SessionState::Rejected
    ) {
        return Err(JpaError::invalid_input(format!(
            "{} 不是异常收尾态；成功走 complete，取消走 cancel，detach 失败走 detach_failed",
            to.label()
        ))
        .with_module("jpa-collector-core::lifecycle")
        .with_operation("terminate"));
    }
    session.error = error;
    advance(session, to, now)
}

// ───────────────────────────── 六径取消 ─────────────────────────────

/// 取消途径 → 终态的**纯函数投影**（§7.6 六条 + `Unknown` 兜底）。
///
/// | 途径 | 终态 | 为何是这个 |
/// |---|---|---|
/// | `UserRequested` | `Cancelled` | §4.3 的 Cancelled 就是「用户不要了」 |
/// | `TimedOut` | `Timeout` | 超时有自己的态，因为它的处置是「调预算/调时长」而不是「别采了」 |
/// | `BudgetExceeded` | `Rejected` | §4.3 明写 Rejected 含「预算」；预算掐停是准入结论，不是失败 |
/// | `IdentityChanged` | `TargetExited` | 身份变了说明**原来那个 JVM 已经不在了**（PID 复用或重启），继续采是采到另一个进程 |
/// | `SecurityPolicy` | `Rejected` | 同上，Rejected 含「策略」；靠 `cancel_reason` 与预算区分 |
/// | `CollectorFault` | `Failed` | 桥崩了/适配器异常是执行失败，且目标 JVM 必须仍是活的（§16.5 第 3 条） |
/// | `Unknown` | `Cancelled` | 兜底：宁可读成「被取消」也不能读成「成功」 |
///
/// `BudgetExceeded` 与 `SecurityPolicy` 落到**同一个**终态是有意的：§4.3 的 Rejected
/// 定义就把三者并列。两者的区别留在 `SessionError::cancel_reason`，报告里仍是两行。
#[must_use]
pub const fn terminal_state_of(reason: CancelReason) -> SessionState {
    match reason {
        CancelReason::UserRequested | CancelReason::Unknown => SessionState::Cancelled,
        CancelReason::TimedOut => SessionState::Timeout,
        CancelReason::BudgetExceeded | CancelReason::SecurityPolicy => SessionState::Rejected,
        CancelReason::IdentityChanged => SessionState::TargetExited,
        CancelReason::CollectorFault => SessionState::Failed,
    }
}

/// 一次取消的结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelDisposition {
    /// 已按 `reason` 转入终态
    Cancelled(SessionState),
    /// 会话早已是终态 ⇒ **幂等空操作**（不得报错、不得改状态、不得再产产物）
    AlreadyTerminal(SessionState),
    /// 已经在 detach 阶段，取消来晚了
    ///
    /// 此时采集部分已经结束，能发生的只有「detach 成功/失败」。把一次迟到的取消
    /// 记成 `Cancelled` 会让一次实际产出成功的会话被读成「用户没要」——
    /// 反过来也一样：不能因为迟到就把 `Detaching` 硬掰成终态。
    TooLate(SessionState),
}

impl CancelDisposition {
    /// 是否真的改了会话状态。
    #[must_use]
    pub const fn changed(self) -> bool {
        matches!(self, CancelDisposition::Cancelled(_))
    }

    /// 结论对应的终态（`TooLate` 给 `None`——它没有终态，只有当前态）。
    #[must_use]
    pub const fn terminal(self) -> Option<SessionState> {
        match self {
            CancelDisposition::Cancelled(state) if state.is_terminal() => Some(state),
            CancelDisposition::AlreadyTerminal(state) => Some(state),
            CancelDisposition::Cancelled(_) | CancelDisposition::TooLate(_) => None,
        }
    }
}

/// 以某个取消原因构造会话错误（`cancel_reason` 与 `code` 分开的理由见
/// `contract::SessionError` 的字段注释）。
#[must_use]
pub fn cancel_error(reason: CancelReason, message: impl Into<String>) -> SessionError {
    SessionError {
        code: format!("CANCELLED_{}", reason.label()),
        message: message.into(),
        cancel_reason: Some(reason),
    }
}

/// 取消一个会话（六径共用入口，幂等）。
///
/// 幂等的两面都要保住：① 对终态再取消**不报错**（否则重试逻辑会把「已经取消」
/// 当成新故障，而 §7.5 的原话是「不应无意间创建多个」——报错驱动的重试正是
/// 「无意间」最常见的原因）；② 有效取消必须写下 `cancel_reason`，
/// 让「谁让我停」在库里可读。
pub fn cancel(
    session: &mut CollectionSession,
    reason: CancelReason,
    message: impl Into<String>,
    now: Timestamp,
) -> Result<CancelDisposition, JpaError> {
    if session.state.is_terminal() {
        return Ok(CancelDisposition::AlreadyTerminal(session.state));
    }
    let target = terminal_state_of(reason);
    if !allowed(session.state, target) {
        // 唯一已知的不可达来源是 Detaching（它的出边只有 Completed / DetachFailed）。
        return Ok(CancelDisposition::TooLate(session.state));
    }
    let error = cancel_error(reason, message);
    // `Rejected`/`Timeout` 这类非 Cancelled 终态也要留原因，否则报告里只剩一个
    // 孤零零的 REJECTED，读不出是预算还是策略。
    session.error = Some(error);
    advance(session, target, now)?;
    Ok(CancelDisposition::Cancelled(target))
}

// ───────────────────────────── 带历史的会话 ─────────────────────────────

/// 一次转移的历史记录（`JPA-03-004 §4.4` 第 4 条「记录开始与结束时间」的中间面）。
///
/// 不派 `Copy`：`kernel::Timestamp` 不是 `Copy`（它带时区/钟域元信总，拷贝要走
/// `clone`）——依赖这一点的代码必须先写下一句「为何可以便宜地搬动它」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transition {
    /// 来源状态
    pub from: SessionState,
    /// 目标状态
    pub to: SessionState,
    /// 发生时刻
    pub at: Timestamp,
}

/// 被跟踪的会话：契约十字段 + 身份代号 + 转移史。
///
/// **它是包装而不是第 11 个字段**：`CollectionSession` 的十个字段是 §4.2 的逐字落点，
/// 也就是 `collection_session` 表的列。把 `generation` 与 `history` 塞进去会让
/// 「库里那一列」与「规范那十个字段」不再等价，落库映射就得挑一遍——挑的过程
/// 就是漂移的开始。
#[derive(Debug, Clone, PartialEq)]
pub struct TrackedSession {
    /// 契约会话
    pub session: CollectionSession,
    /// 目标身份代号（与 `CollectionHandle::generation` 同源，用于二次校验）
    pub generation: u64,
    /// 转移历史（首项是出生态 `Created`）
    pub history: Vec<Transition>,
}

impl TrackedSession {
    /// 以契约会话出生（历史首项记 `Created`）。
    #[must_use]
    pub fn new(session: CollectionSession, generation: u64) -> Self {
        let history = vec![Transition {
            from: session.state,
            to: session.state,
            at: session.started_at.clone(),
        }];
        Self {
            session,
            generation,
            history,
        }
    }

    /// 当前状态。
    #[must_use]
    pub fn state(&self) -> SessionState {
        self.session.state
    }

    /// 推进并记账。非法转移时**不留下半条历史**（先判后写）。
    pub fn advance(&mut self, to: SessionState, now: Timestamp) -> Result<(), JpaError> {
        let from = self.session.state;
        advance(&mut self.session, to, now.clone())?;
        self.history.push(Transition { from, to, at: now });
        Ok(())
    }

    /// 取消并记账（幂等：`AlreadyTerminal` / `TooLate` 都不追加历史）。
    pub fn cancel(
        &mut self,
        reason: CancelReason,
        message: impl Into<String>,
        now: Timestamp,
    ) -> Result<CancelDisposition, JpaError> {
        let from = self.session.state;
        let disposition = cancel(&mut self.session, reason, message, now.clone())?;
        if disposition.changed() {
            self.history.push(Transition {
                from,
                to: self.session.state,
                at: now,
            });
        }
        Ok(disposition)
    }

    /// 会话是否自洽（转发到契约层，包一层是为了让「历史」也参与判定）。
    ///
    /// 历史侧多加了三条 `CollectionSession` 自己判不出的：
    /// 1. 历史首项必须是出生态 `Created`；
    /// 2. 历史时刻不得倒退（同一秒允许，倒退说明调用方喂了旧时钟）；
    /// 3. 历史末项必须与会话当前状态一致（不一致说明有人绕过 [`Self::advance`] 直接改字段）。
    #[must_use]
    pub fn is_well_formed(&self) -> bool {
        if !self.session.is_well_formed() {
            return false;
        }
        let Some(first) = self.history.first() else {
            return false;
        };
        if first.from != SessionState::Created || first.to != SessionState::Created {
            return false;
        }
        if self
            .history
            .last()
            .is_none_or(|last| last.to != self.session.state)
        {
            return false;
        }
        self.history.windows(2).all(|pair| {
            let (previous, next) = (&pair[0], &pair[1]);
            // 允许等时刻（毫秒粒度内两步连发），不允许倒退。
            next.at.unix_millis().is_none_or(|later| {
                previous
                    .at
                    .unix_millis()
                    .is_none_or(|earlier| later >= earlier)
            })
        })
    }

    /// 沿历史路径是否真的每步合法（用例 `history_always_records_a_legal_path` 用它
    /// 反证「记账与判定不会各说各话」）。
    #[must_use]
    pub fn history_is_legal(&self) -> bool {
        self.history.windows(2).all(|pair| {
            // 出生项是 (Created → Created)，跳过自环
            pair[0].to == pair[1].from && allowed(pair[0].to, pair[1].to)
        })
    }
}

// ───────────────────────────── 幂等台账 ─────────────────────────────

/// 已完成条目的默认保留上限（超过即按插入顺序淘汰最旧的完成项）。
///
/// 台账必须**有界**：一个跑了几小时的 `jpa monitor watch` 如果每个采样周期都留下
/// 一条永久记录，这就是一个我们自己造的内存泄漏——与 POC-15 抓到的全局计数污染
/// 同族（都是「观测面本身成了被观测的负担」）。上限只淘汰**已完成**项，
/// `InFlight` 永不淘汰（淘汰一个在跑的会话等于允许同一个请求再起一个）。
pub const DEFAULT_MAX_RETAINED_FINISHED: usize = 1_024;

/// 请求指纹：判「同键同内容」还是「同键不同内容」。
///
/// 只取**会影响产物身份**的四项。故意不取 `budget` 与 `sampling`：一次重放带着
/// 更小的预算继续用已有产物是正确行为，把它判成碰撞会导致「重试必失败」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestFingerprint {
    /// 适配器标签
    pub adapter: &'static str,
    /// 目标 PID（寻址提示，与 identity 一起才构成身份）
    pub pid: u32,
    /// 已校验的 JVM 身份（未校验为 `None`）
    pub identity: Option<String>,
    /// 采集内容标签：`METRICS` 或产物种类标签
    pub scope_tag: &'static str,
}

impl RequestFingerprint {
    /// 从请求取指纹。
    #[must_use]
    pub fn of(request: &CollectionRequest) -> Self {
        Self {
            adapter: request.adapter.as_str(),
            pid: request.target.pid,
            identity: request.target.identity.map(|identity| identity.to_string()),
            scope_tag: scope_tag(&request.scope),
        }
    }

    /// 是否为高开销请求（heap dump 的重放保护更严）。
    ///
    /// 不写 `const`：`matches!` 在常量里比 `str` 不合法（`str` 不可编译期比较），
    /// 而把判定改成枚举得推翻 [`Self::scope_tag`] 的静态串形状——标签本来就是
    /// 报告要的东西，不值得为 `const` 多养一套。
    #[must_use]
    pub fn is_high_cost(&self) -> bool {
        self.scope_tag == "HEAP_DUMP"
    }
}

/// 采集内容标签（静态串，避免把指纹变成一堆 `String`）。
#[must_use]
fn scope_tag(scope: &CollectionScope) -> &'static str {
    match scope {
        CollectionScope::Metrics(_) => "METRICS",
        CollectionScope::Artifact(kind) => match kind {
            ArtifactKind::ThreadDump => "THREAD_DUMP",
            ArtifactKind::JfrRecording => "JFR_RECORDING",
            ArtifactKind::HeapDump => "HEAP_DUMP",
            ArtifactKind::GcLogSlice => "GC_LOG_SLICE",
            // Stage 8（D-223）：OTLP 推送载荷。旧四种标签未动 ⇒ 已有幂等台账
            // 的 `request_id` 指纹不会因本行而漂移。
            ArtifactKind::OtlpExport => "OTLP_EXPORT",
            // 兜底位也要有名：把 Unknown 读成某个具体种类就是伪造。
            ArtifactKind::Unknown => "UNKNOWN",
        },
    }
}

/// 一个 `request_id` 的台账条目。
#[derive(Debug, Clone, PartialEq)]
struct LedgerEntry {
    session_id: CollectionSessionId,
    fingerprint: RequestFingerprint,
    state: LedgerState,
    /// 已登记产物数（幂等的直接断言点：第二次登记必须失败）
    artifacts: usize,
}

/// 条目阶段（**不是** `SessionState` 的副本：只有「还在跑 / 已落定」两档）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerState {
    /// 已受理，会话尚未落定
    InFlight,
    /// 会话已到终态
    Done,
}

/// 台账对一次提交的答复。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LedgerDecision {
    /// 新请求：可以启动（调用方须随后 [`SessionLedger::commit`] 绑定会话身份）
    New,
    /// 同键同内容且**仍在运行**：交回原会话，不得再起一个桥
    InFlight(CollectionSessionId),
    /// 同键同内容且已完成：交回原会话与既有产物数，不得再产第二份
    Replay {
        /// 原会话身份
        session_id: CollectionSessionId,
        /// 原会话已登记的产物数
        artifacts: usize,
    },
    /// 同键**不同内容**：幂等键碰撞，必须拒
    Conflict {
        /// 已占用的会话身份
        session_id: CollectionSessionId,
    },
}

impl LedgerDecision {
    /// 是否允许调用方真的去启动采集。
    #[must_use]
    pub const fn may_start(&self) -> bool {
        matches!(self, LedgerDecision::New)
    }

    /// 答复里携带的既有会话身份（`New` 为 `None`）。
    #[must_use]
    pub fn existing(&self) -> Option<CollectionSessionId> {
        match self {
            LedgerDecision::New => None,
            LedgerDecision::InFlight(session_id)
            | LedgerDecision::Replay { session_id, .. }
            | LedgerDecision::Conflict { session_id } => Some(*session_id),
        }
    }
}

/// `request_id` 幂等台账（`JPA-05-001 §7.5` 的唯一落点）。
///
/// 撞键计数用原子量而不是 [`std::cell::Cell`]：台账是给多个采集线程共用的，
/// 而 `check(&self)` 必须是**只读判定 + 只增计数**（不能为了让计数可写而把
/// `check` 改成 `&mut self`——`Collector::preflight` 拿的是 `&self`）。
#[derive(Debug)]
pub struct SessionLedger {
    entries: BTreeMap<String, LedgerEntry>,
    /// 插入顺序（用于「淘汰最旧的完成项」——`BTreeMap` 的键序是字典序，不是时序）
    order: Vec<String>,
    max_retained_finished: usize,
    pruned: usize,
    conflicts: AtomicUsize,
}

impl Clone for SessionLedger {
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
            order: self.order.clone(),
            max_retained_finished: self.max_retained_finished,
            pruned: self.pruned,
            conflicts: AtomicUsize::new(self.conflicts()),
        }
    }
}

impl Default for SessionLedger {
    fn default() -> Self {
        Self::with_retention(DEFAULT_MAX_RETAINED_FINISHED)
    }
}

impl SessionLedger {
    /// 指定保留上限构造（0 表示「一个完成项都不留」，用于短命 CLI 进程）。
    #[must_use]
    pub fn with_retention(max_retained_finished: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            order: Vec::new(),
            max_retained_finished,
            pruned: 0,
            conflicts: AtomicUsize::new(0),
        }
    }

    /// 当前条目数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 被淘汰的完成项数（必须披露：淘汰意味着「更早的重放现在会被当成新请求」）。
    #[must_use]
    pub const fn pruned(&self) -> usize {
        self.pruned
    }

    /// 撞键次数（= 台账答复 [`LedgerDecision::Conflict`] 的次数，含 `preflight`
    /// 阶段的只读询问）。在 `check` 里累加而不是只在 `commit` 里累加，是因为
    /// 预检发现碰撞后根本不会走到 `commit`——只在提交时计数等于把最常见的那次
    /// 拒绝从度量里擦掉（「不得静默」）。
    #[must_use]
    pub fn conflicts(&self) -> usize {
        self.conflicts.load(Ordering::Relaxed)
    }

    /// 某个 `request_id` 的当前阶段。
    #[must_use]
    pub fn state_of(&self, request_id: &str) -> Option<LedgerState> {
        self.entries.get(request_id).map(|entry| entry.state)
    }

    /// 某个 `request_id` 已登记的产物数（未登记为 0，不区分「没见过」与「零产物」
    /// 是因为两个答案在这里的行为一致：都不该重放）。
    #[must_use]
    pub fn artifact_count(&self, request_id: &str) -> usize {
        self.entries
            .get(request_id)
            .map_or(0, |entry| entry.artifacts)
    }

    /// 受理一次请求：**只判定，不改台账**。
    ///
    /// 拆成「判定 + 提交」两步是为了让 `preflight` 也能问同一个问题而不产生副作用
    /// （`Collector::preflight` 的零副作用要求）。两步之间若并发提交，第二步会
    /// 返回碰撞而不是静默覆盖——这是有意的：静默覆盖等于两个会话共用一个键。
    #[must_use]
    pub fn check(&self, request: &CollectionRequest) -> LedgerDecision {
        let Some(entry) = self.entries.get(&request.request_id) else {
            return LedgerDecision::New;
        };
        if entry.fingerprint != RequestFingerprint::of(request) {
            self.conflicts.fetch_add(1, Ordering::Relaxed);
            return LedgerDecision::Conflict {
                session_id: entry.session_id,
            };
        }
        match entry.state {
            LedgerState::InFlight => LedgerDecision::InFlight(entry.session_id),
            LedgerState::Done => LedgerDecision::Replay {
                session_id: entry.session_id,
                artifacts: entry.artifacts,
            },
        }
    }

    /// 提交一次新请求（只有 [`Self::check`] 答 `New` 时才应调用）。
    ///
    /// 已存在即返回 `Err`——包括「同内容重复提交」：那种情况调用方该走
    /// [`LedgerDecision::InFlight`] 交回原会话，而不是拿一个新 `session_id` 覆盖旧的。
    pub fn commit(&mut self, request: &CollectionRequest) -> Result<LedgerDecision, JpaError> {
        // 计数在 `check` 里已经做过，这里不得再加一次（同一次拒绝计两遍）。
        let decision = self.check(request);
        if !matches!(decision, LedgerDecision::New) {
            return Err(unexpected_submit(&request.request_id, &decision));
        }
        self.entries.insert(
            request.request_id.clone(),
            LedgerEntry {
                session_id: request.session_id,
                fingerprint: RequestFingerprint::of(request),
                state: LedgerState::InFlight,
                artifacts: 0,
            },
        );
        self.order.push(request.request_id.clone());
        self.prune();
        Ok(LedgerDecision::New)
    }

    /// 登记一份产物。返回 `false` 表示「这个键已经有产物了，本次是重放」。
    ///
    /// 这是「重放不得产生两份产物」的**唯一硬闸**：它不看状态、只看键，
    /// 因此即使调用方绕过 `check` 直接采第二次，第二份也登记不上。
    /// 未提交的键必须先 [`Self::commit`]（否则一个临时 request_id 就能凭空产一份产物）。
    pub fn record_artifact(&mut self, request_id: &str) -> Result<bool, JpaError> {
        let Some(entry) = self.entries.get_mut(request_id) else {
            return Err(JpaError::invalid_input(format!(
                "未提交的 request_id 不能登记产物：{request_id}（幂等台账是产物的唯一登记口）"
            ))
            .with_module("jpa-collector-core::lifecycle")
            .with_operation("record_artifact"));
        };
        if entry.artifacts > 0 {
            return Ok(false);
        }
        entry.artifacts = entry.artifacts.saturating_add(1);
        Ok(true)
    }

    /// 会话落定（终态）。
    ///
    /// 落定后立即裁剪：上限只在「有东西可淘汰的时刻」才有意义，而那个时刻就是
    /// 条目转 `Done` 的那一刻——只在 `commit` 里裁剪会让一个长跑 watch 的台账
    /// 在两次提交之间无界增长（上限就成了装饰）。
    pub fn finish(&mut self, request_id: &str, session_id: CollectionSessionId) {
        // 会话身份必须对得上：对不上说明两个请求共用了键，此时**不覆盖**，
        // 也不裁剪（一次越权的 finish 不得对台账产生任何可观测影响）。
        let Some(entry) = self.entries.get_mut(request_id) else {
            return;
        };
        if entry.session_id != session_id {
            return;
        }
        entry.state = LedgerState::Done;
        self.prune();
    }

    /// 保留上限裁剪：只淘汰最旧的**已完成**项。
    fn prune(&mut self) {
        let finished: Vec<&str> = self
            .order
            .iter()
            .filter(|key| {
                self.entries
                    .get(key.as_str())
                    .is_some_and(|entry| entry.state == LedgerState::Done)
            })
            .map(String::as_str)
            .collect();
        let excess = finished.len().saturating_sub(self.max_retained_finished);
        if excess == 0 {
            return;
        }
        for key in finished.iter().take(excess) {
            self.entries.remove(*key);
            self.pruned = self.pruned.saturating_add(1);
        }
        self.order.retain(|key| self.entries.contains_key(key));
    }
}

/// 对已存在键的重复提交：报错而不是静默覆盖。
fn unexpected_submit(request_id: &str, decision: &LedgerDecision) -> JpaError {
    JpaError::invalid_input(format!(
        "request_id {request_id} 已被台账接受（{}），不得重复提交覆盖幂等键",
        match decision {
            LedgerDecision::New => unreachable!("调用方仅在 New 之外才会到这里"),
            LedgerDecision::InFlight(_) => "仍在运行",
            LedgerDecision::Replay { .. } => "已完成",
            LedgerDecision::Conflict { .. } => "同键但内容不同（碰撞）",
        }
    ))
    .with_module("jpa-collector-core::lifecycle")
    .with_operation("commit")
}

// ─────────────────────────────── 用例 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::OnlineBudget;
    use crate::contract::{AdapterId, BridgeId, CollectionTarget, SamplingPolicy};
    use jpa_kernel::{Duration, ErrorKind, JvmInstanceId};

    fn request_with(id: &str, pid: u32, scope: CollectionScope) -> CollectionRequest {
        CollectionRequest::new(
            id,
            AdapterId::JMX,
            CollectionTarget::unverified(pid),
            scope,
            OnlineBudget::default(),
        )
        .expect("非空 request_id 必须构造成功")
    }

    fn thread_dump(id: &str, pid: u32) -> CollectionRequest {
        request_with(id, pid, CollectionScope::Artifact(ArtifactKind::ThreadDump))
    }

    fn heap_dump(id: &str, pid: u32) -> CollectionRequest {
        request_with(id, pid, CollectionScope::Artifact(ArtifactKind::HeapDump))
    }

    fn session_for(request: &CollectionRequest) -> CollectionSession {
        CollectionSession::new(
            request.session_id,
            request.target.pid,
            BridgeId::UNBOUND,
            "collect",
        )
    }

    /// 把会话推到 `Executing`（合法路径，一步一断言）。
    fn run_to_executing(tracked: &mut TrackedSession, now: &Timestamp) {
        let identity = JvmInstanceId::new();
        tracked.session.jvm_instance_id = Some(identity);
        for state in [
            SessionState::Validating,
            SessionState::Attaching,
            SessionState::Attached,
            SessionState::Executing,
        ] {
            tracked
                .advance(state, now.clone())
                .unwrap_or_else(|error| panic!("{identity} → {} 必须合法：{error}", state.label()));
        }
    }

    #[test]
    fn transition_table_covers_every_state_and_matches_terminals() {
        // 表必须逐一点名 13 个状态：漏一个会静默变成「没有任何出边」。
        assert_eq!(TRANSITIONS.len(), SessionState::ALL.len());
        for state in SessionState::ALL {
            assert!(
                TRANSITIONS.iter().any(|(from, _)| *from == state),
                "{} 不在转移表里",
                state.label()
            );
            assert_eq!(
                legal_targets(state).is_empty(),
                state.is_terminal(),
                "{}：终态不该有出边，非终态不该是死路",
                state.label()
            );
        }
        // 边数是一起演进的信号量：加边要加断言。
        assert_eq!(SessionMachine::edge_count(), 31);
    }

    #[test]
    fn success_path_is_created_validating_attaching_attached_executing_detaching_completed() {
        let request = thread_dump("req-happy", 1001);
        let mut tracked = TrackedSession::new(session_for(&request), 1);
        let now = Timestamp::now();
        run_to_executing(&mut tracked, &now);
        assert_eq!(tracked.state(), SessionState::Executing);
        // 关键：Executing 不能直接到 Completed（跳过 detach 的成功没有证据位）
        assert!(!allowed(SessionState::Executing, SessionState::Completed));
        assert!(allowed(SessionState::Detaching, SessionState::Completed));
        tracked
            .advance(SessionState::Detaching, now.clone())
            .unwrap();
        // Detaching 仍在途：既没有 ended_at 也没有结果，此时它是自洽的
        assert!(tracked.session.ended_at.is_none());
        assert!(tracked.session.result.is_none());
        assert!(tracked.session.is_well_formed(), "在途态本就自洽");
        // 反证真正不自洽的形状：绕过 `complete` 直接把状态扳成成功。
        // 这正是 `advance` 必须是唯一写入点的原因——手工改字段能造出“没结果的 Completed”。
        tracked.session.state = SessionState::Completed;
        assert!(
            !tracked.session.is_well_formed(),
            "没有结果的 Completed 是一句没有依据的话"
        );
    }

    #[test]
    fn terminal_states_accept_nothing() {
        for terminal in SessionState::ALL.iter().filter(|state| state.is_terminal()) {
            for target in SessionState::ALL {
                assert!(
                    !allowed(*terminal, target),
                    "终态 {} 不该还能到 {}",
                    terminal.label(),
                    target.label()
                );
            }
        }
    }

    #[test]
    fn advance_is_the_only_writer_of_state_and_ended_at() {
        let request = thread_dump("req-advance", 1002);
        let mut session = session_for(&request);
        let now = Timestamp::now();
        assert!(session.ended_at.is_none());
        // 非法转移既不报错也留不下痕迹？不：必须报错且状态不变。
        let error = advance(&mut session, SessionState::Completed, now.clone())
            .expect_err("Created 不能直接 Completed");
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert_eq!(session.state, SessionState::Created);
        assert!(session.ended_at.is_none());
        // 合法推进：非终态不写 ended_at
        advance(&mut session, SessionState::Validating, now.clone()).unwrap();
        assert!(session.ended_at.is_none());
        // 异常收尾：写终态 + 写 ended_at
        terminate(
            &mut session,
            SessionState::Failed,
            Some(SessionError {
                code: "BRIDGE_SPAWN_FAILED".to_owned(),
                message: "桥起不来".to_owned(),
                cancel_reason: None,
            }),
            now.clone(),
        )
        .unwrap();
        assert!(session.ended_at.is_some());
        assert!(session.is_well_formed());
    }

    #[test]
    fn terminate_refuses_to_borrow_the_cancellation_and_success_states() {
        let request = thread_dump("req-terminate", 1003);
        let mut session = session_for(&request);
        let now = Timestamp::now();
        for illegal in [
            SessionState::Completed,
            SessionState::Cancelled,
            SessionState::DetachFailed,
        ] {
            let error = terminate(&mut session, illegal, None, now.clone())
                .expect_err("这三个终态都不该由 terminate 到达");
            assert_eq!(error.kind(), ErrorKind::InvalidInput);
            assert_eq!(session.state, SessionState::Created, "被拒的调用不得留痕");
        }
    }

    #[test]
    fn all_six_cancellation_paths_reach_a_distinct_verdict() {
        // §7.6 六条逐条点名（`Unknown` 是第七个兜底位，不算途径）。
        let expected = [
            (CancelReason::UserRequested, SessionState::Cancelled),
            (CancelReason::TimedOut, SessionState::Timeout),
            (CancelReason::BudgetExceeded, SessionState::Rejected),
            (CancelReason::IdentityChanged, SessionState::TargetExited),
            (CancelReason::SecurityPolicy, SessionState::Rejected),
            (CancelReason::CollectorFault, SessionState::Failed),
        ];
        assert_eq!(expected.len(), 6);
        for (reason, state) in expected {
            assert_eq!(terminal_state_of(reason), state, "{reason:?}");
            // 每条途径都必须真的能从 Executing 走到它的终态，否则表与投影不一致。
            assert!(
                allowed(SessionState::Executing, state),
                "{} → {} 不在表里，这条取消途径无路可走",
                SessionState::Executing.label(),
                state.label()
            );
        }
        // 六径只落五个终态：Rejected 由预算与策略共用（区别留在 cancel_reason）。
        let distinct: BTreeMap<_, _> = expected.iter().map(|(_, state)| (*state, ())).collect();
        assert_eq!(distinct.len(), 5);
        assert_eq!(
            terminal_state_of(CancelReason::Unknown),
            SessionState::Cancelled
        );
    }

    #[test]
    fn cancellation_records_who_asked_for_it_not_just_that_it_stopped() {
        let request = thread_dump("req-cancel", 1004);
        let mut tracked = TrackedSession::new(session_for(&request), 7);
        let now = Timestamp::now();
        run_to_executing(&mut tracked, &now);

        let disposition = tracked
            .cancel(CancelReason::BudgetExceeded, "会话磁盘到顶", now.clone())
            .unwrap();
        assert_eq!(
            disposition,
            CancelDisposition::Cancelled(SessionState::Rejected)
        );
        assert_eq!(disposition.terminal(), Some(SessionState::Rejected));
        let error = tracked.session.error.as_ref().expect("取消必须留下原因");
        assert_eq!(error.cancel_reason, Some(CancelReason::BudgetExceeded));
        assert_eq!(error.code, "CANCELLED_BUDGET_EXCEEDED");
        assert!(tracked.session.is_well_formed());
        assert!(tracked.is_well_formed());
        assert!(tracked.history_is_legal());
    }

    #[test]
    fn cancelling_a_terminal_session_is_an_idempotent_no_op() {
        // §7.5 的反面：报错驱动的重试是「无意间创建多个」最常见的原因。
        let request = thread_dump("req-idem-cancel", 1005);
        let mut tracked = TrackedSession::new(session_for(&request), 1);
        let now = Timestamp::now();
        run_to_executing(&mut tracked, &now);
        let first = tracked
            .cancel(CancelReason::UserRequested, "用户取消", now.clone())
            .unwrap();
        assert!(first.changed());
        let history_len = tracked.history.len();
        for reason in [
            CancelReason::UserRequested,
            CancelReason::TimedOut,
            CancelReason::CollectorFault,
        ] {
            let again = tracked
                .cancel(reason, "迟到的取消", now.clone())
                .expect("对终态取消不得报错");
            assert_eq!(
                again,
                CancelDisposition::AlreadyTerminal(SessionState::Cancelled)
            );
            assert!(!again.changed());
        }
        assert_eq!(tracked.history.len(), history_len, "空操作不得追加历史");
        // 原因不得被迟到取消改写（否则「用户取消」会被读成「超时」）
        assert_eq!(
            tracked.session.error.as_ref().and_then(|e| e.cancel_reason),
            Some(CancelReason::UserRequested)
        );
    }

    #[test]
    fn a_late_cancellation_during_detach_does_not_fabricate_an_outcome() {
        let request = thread_dump("req-late", 1006);
        let mut tracked = TrackedSession::new(session_for(&request), 1);
        let now = Timestamp::now();
        run_to_executing(&mut tracked, &now);
        tracked
            .advance(SessionState::Detaching, now.clone())
            .unwrap();
        let disposition = tracked
            .cancel(CancelReason::UserRequested, "已经来不及了", now.clone())
            .unwrap();
        assert_eq!(
            disposition,
            CancelDisposition::TooLate(SessionState::Detaching)
        );
        assert!(!disposition.changed());
        assert_eq!(
            tracked.state(),
            SessionState::Detaching,
            "迟到取消不得掰状态"
        );
        assert!(disposition.terminal().is_none());
        // detach 仍然只有两个合法结论
        tracked
            .advance(SessionState::DetachFailed, now.clone())
            .expect("DetachFailed 必须仍可达");
        assert!(
            !tracked.state().is_success(),
            "§4.4 第 6 条：detach 失败不是成功"
        );
    }

    #[test]
    fn replayed_request_never_starts_a_second_bridge() {
        // §7.5 正面：同 request_id 重放交回原会话，且明确告知「不许起第二个」。
        let mut ledger = SessionLedger::default();
        let request = heap_dump("req-heap-1", 2001);
        assert_eq!(ledger.check(&request), LedgerDecision::New);
        assert!(ledger.check(&request).may_start());
        ledger.commit(&request).unwrap();

        // 第二次提交：内容完全一致，但 session_id 是新的（`CollectionRequest::new` 会发新的）
        let mut replay = heap_dump("req-heap-1", 2001);
        replay.session_id = CollectionSessionId::new();
        match ledger.check(&replay) {
            LedgerDecision::InFlight(session_id) => {
                assert_eq!(session_id, request.session_id, "必须交回**原**会话");
                assert_ne!(session_id, replay.session_id);
            }
            other => panic!("应判 InFlight，实得 {other:?}"),
        }
        // 直接 commit 必须报错而不是覆盖
        let error = ledger.commit(&replay).expect_err("重放不得二次提交");
        assert!(error.summary().contains("仍在运行"), "{error}");
        assert_eq!(ledger.len(), 1, "台账里只能有一条");
    }

    #[test]
    fn a_second_artifact_under_the_same_key_is_refused_not_counted() {
        // 「重放不得产生两份产物」的硬闸。
        let mut ledger = SessionLedger::default();
        let request = heap_dump("req-heap-2", 2002);
        ledger.commit(&request).unwrap();
        assert!(
            ledger.record_artifact("req-heap-2").unwrap(),
            "第一份必须登记上"
        );
        assert!(
            !ledger.record_artifact("req-heap-2").unwrap(),
            "第二份必须被拒"
        );
        assert_eq!(ledger.artifact_count("req-heap-2"), 1);
        // 完成后仍是 1
        ledger.finish("req-heap-2", request.session_id);
        let mut again = heap_dump("req-heap-2", 2002);
        again.session_id = request.session_id;
        assert_eq!(
            ledger.check(&again),
            LedgerDecision::Replay {
                session_id: request.session_id,
                artifacts: 1
            }
        );
        assert!(!ledger.record_artifact("req-heap-2").unwrap());
        // 未提交的键凭空产产物必须报错
        assert!(ledger.record_artifact("never-committed").is_err());
    }

    #[test]
    fn the_same_key_with_a_different_payload_is_a_conflict_not_a_replay() {
        let mut ledger = SessionLedger::default();
        let first = thread_dump("req-collide", 3001);
        ledger.commit(&first).unwrap();

        // 同一个键换一个目标 PID
        let other_pid = thread_dump("req-collide", 3002);
        assert_eq!(
            ledger.check(&other_pid),
            LedgerDecision::Conflict {
                session_id: first.session_id
            }
        );
        // 同一个键换一种产物
        let other_kind = heap_dump("req-collide", 3001);
        assert!(matches!(
            ledger.check(&other_kind),
            LedgerDecision::Conflict { .. }
        ));
        let error = ledger.commit(&other_kind).expect_err("碰撞必须拒");
        assert!(error.summary().contains("碰撞"), "{error}");
        // 三次答复都是一次真实的拒绝（两次 check + 一次 commit 内部的再次询问），
        // 每一次都必须可见——计数少于实际拒绝次数就是静默。
        assert_eq!(ledger.conflicts(), 3, "每一次拒绝都要计数，不得静默");
    }

    #[test]
    fn fingerprint_ignores_budget_and_sampling_but_never_the_identity() {
        let mut ledger = SessionLedger::default();
        let first = thread_dump("req-fp", 4001);
        ledger.commit(&first).unwrap();

        // 带着更小预算的重放仍是重放（重试时收紧预算是正确行为）
        let mut tighter = thread_dump("req-fp", 4001);
        tighter.budget = OnlineBudget::heap_dump();
        tighter.sampling = Some(SamplingPolicy::new(
            Duration::from_nanos(1_000_000_000),
            Duration::from_nanos(0),
        ));
        assert_eq!(
            ledger.check(&tighter),
            LedgerDecision::InFlight(first.session_id)
        );

        // 但身份一旦校验出来并变了，就不是同一个请求
        let mut verified = thread_dump("req-fp", 4001);
        verified.target.identity = Some(JvmInstanceId::new());
        verified.target.verified = true;
        assert!(matches!(
            ledger.check(&verified),
            LedgerDecision::Conflict { .. }
        ));
        // 高开销判定只看产物种类
        assert!(
            !RequestFingerprint::of(&first).is_high_cost(),
            "thread dump 不是高开销"
        );
        assert!(RequestFingerprint::of(&heap_dump("x", 1)).is_high_cost());
    }

    #[test]
    fn finish_never_rewrites_another_sessions_conclusion() {
        let mut ledger = SessionLedger::default();
        let first = thread_dump("req-mine", 5001);
        ledger.commit(&first).unwrap();
        // 拿别人的 request_id + 自己的 session_id 来 finish：必须是不留痕的 no-op
        ledger.finish("req-mine", CollectionSessionId::new());
        assert_eq!(
            ledger.state_of("req-mine"),
            Some(LedgerState::InFlight),
            "身份不符不得改写结论"
        );
        ledger.finish("req-mine", first.session_id);
        assert_eq!(ledger.state_of("req-mine"), Some(LedgerState::Done));
        // 幂等
        ledger.finish("req-mine", first.session_id);
        assert_eq!(ledger.state_of("req-mine"), Some(LedgerState::Done));
    }

    #[test]
    fn the_ledger_is_bounded_and_says_so() {
        // 一个长跑的 watch 不能靠无界 BTreeMap 活着（POC-15 同族：观测面自己成为负担）。
        let mut ledger = SessionLedger::with_retention(2);
        let mut ids = Vec::new();
        for index in 0..5 {
            let request = thread_dump(&format!("req-{index}"), 6000 + index);
            ids.push(request.session_id);
            ledger.commit(&request).unwrap();
            ledger.finish(&format!("req-{index}"), request.session_id);
        }
        assert_eq!(ledger.len(), 2, "只留最新两条完成项");
        assert_eq!(ledger.pruned(), 3);
        assert!(ledger.state_of("req-0").is_none());
        assert_eq!(
            ledger.state_of("req-4"),
            Some(LedgerState::Done),
            "最新一条必须在"
        );
    }

    #[test]
    fn in_flight_entries_are_never_pruned() {
        // 淘汰一个在跑的会话等于允许同一个请求再起一个——正是要防的事。
        let mut ledger = SessionLedger::with_retention(1);
        let running = thread_dump("req-running", 7001);
        ledger.commit(&running).unwrap();
        for index in 0..4 {
            let done = thread_dump(&format!("req-done-{index}"), 7100 + index);
            ledger.commit(&done).unwrap();
            ledger.finish(&format!("req-done-{index}"), done.session_id);
        }
        assert_eq!(
            ledger.state_of("req-running"),
            Some(LedgerState::InFlight),
            "InFlight 永不被淘汰"
        );
        assert_eq!(
            ledger.check(&running),
            LedgerDecision::InFlight(running.session_id)
        );
    }

    #[test]
    fn tracked_history_starts_at_created_and_stays_consistent() {
        let request = thread_dump("req-history", 8001);
        let mut tracked = TrackedSession::new(session_for(&request), 3);
        assert_eq!(tracked.history.len(), 1);
        assert!(tracked.is_well_formed());
        let now = Timestamp::now();
        run_to_executing(&mut tracked, &now);
        assert_eq!(tracked.history.len(), 5, "出生项 + 四步推进");
        assert!(tracked.history_is_legal());
        // 绕过 advance 直接改字段必须被 is_well_formed 抓到
        let mut tampered = tracked.clone();
        tampered.session.state = SessionState::Completed;
        assert!(
            !tampered.is_well_formed(),
            "历史末项与当前状态不符时不得自证清白"
        );
    }

    #[test]
    fn identity_change_cancels_rather_than_collects_a_different_jvm() {
        // §7.6 第 4 条 + contract::CollectionHandle 的 generation 语义合流点：
        // 代号住在句柄与会话两处，取同一个字段号而不另建一套。
        let request = thread_dump("req-gen", 9001);
        let mut tracked = TrackedSession::new(session_for(&request), 42);
        let now = Timestamp::now();
        run_to_executing(&mut tracked, &now);
        // 观测到代号变了
        let observed = 43;
        assert_ne!(tracked.generation, observed);
        let disposition = tracked
            .cancel(CancelReason::IdentityChanged, "PID 复用", now.clone())
            .unwrap();
        assert_eq!(
            disposition,
            CancelDisposition::Cancelled(SessionState::TargetExited)
        );
        assert_eq!(tracked.state(), SessionState::TargetExited);
        assert_eq!(
            tracked.session.error.as_ref().and_then(|e| e.cancel_reason),
            Some(CancelReason::IdentityChanged)
        );
    }

    #[test]
    fn scope_tags_are_stable_and_never_claim_an_unmodelled_kind() {
        let cases = [
            (
                CollectionScope::Artifact(ArtifactKind::ThreadDump),
                "THREAD_DUMP",
            ),
            (
                CollectionScope::Artifact(ArtifactKind::JfrRecording),
                "JFR_RECORDING",
            ),
            (
                CollectionScope::Artifact(ArtifactKind::HeapDump),
                "HEAP_DUMP",
            ),
            (
                CollectionScope::Artifact(ArtifactKind::GcLogSlice),
                "GC_LOG_SLICE",
            ),
            // Stage 8 补的第六值（D-223）。`scope_tag` 的 `match` 是穷举的，漏新值
            // 会编译失败；本行把「每个取值都真有一个非兜底标签」钉在测试面上，
            // 使得“改了 `ALL` 但忘了改标签表”不会只靠编译器兼顾。
            (
                CollectionScope::Artifact(ArtifactKind::OtlpExport),
                "OTLP_EXPORT",
            ),
            (CollectionScope::Artifact(ArtifactKind::Unknown), "UNKNOWN"),
        ];
        assert_eq!(cases.len(), ArtifactKind::ALL.len());
        for (scope, tag) in cases {
            assert_eq!(scope_tag(&scope), tag);
        }
        assert_eq!(scope_tag(&CollectionScope::Metrics(Vec::new())), "METRICS");
    }
}
