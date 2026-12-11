//! 诊断业务态 ↔ 调度器状态的唯一映射表（计划 §Stage 2「任务状态机裁定」落码面）。
//!
//! # 为什么这张表住在本 crate 而不是 `domain`
//!
//! `domain` 依架构守护只能依赖 `kernel`（`crates/domain/src/lib.rs` 硬约束 2，
//! 由 `architecture_guard.rs` 以真实依赖图守护），拿不到 `jpa_task::TaskState`。
//! 本 crate 是同时合法看见 `jpa-domain::diagnostic::DiagnosticPhase` 与
//! `jpa-task::TaskState` 的最上层，因此映射表放这里才可能只有一份。
//!
//! # 为什么这不是「第二个 FSM 引擎」
//!
//! 本模块没有状态、没有事件、不驱动转换、不落库，只回答两个纯粹的问题：
//! 「这个业务态在调度器侧对应哪个态」与「那个调度态能否唯一回指一个业务态」。
//! §7.3 那张状态图的**转换合法性**不在这里执行（那属 Stage 7 的
//! `probe::lifecycle`，且必须复用 `TaskState::can_transition_to`），
//! 本模块只提供 [`PHASE_EDGES`] 这一份 §7.3 边的**声明式转录**用于一致性断言。
//!
//! # 刻意不做的断言，以及为什么（重要）
//!
//! 一个看起来很自然的加强断言是「§7.3 的每条边在调度器状态图上也必须可达」。
//! **本模块不做这条断言**，因为它在当前映射下不可满足：`STOPPING → FINALIZING`
//! 对应 `Cancelling → Running`，而 `TaskState::Cancelling` 的唯一出边是
//! `Cancelled`（`crates/task/src/core.rs` 的 `allowed_targets()`）。
//!
//! 这不是映射选错了，而是两套词表的**切分维度不同**：§7.3 把「停止后收尾」建模成
//! 两个业务态，而调度器认为「一旦进入 Cancelling 就只有 Cancelled 一条路」。
//! 与其为了过这条断言把 `FINALIZING` 改映射成 `Completed`（那会让「正在整理结果」
//! 被读成「已完成」，是更严重的假象），不如把不可满足点写成用例钉住并给出理由
//! ——见测试 `edge_preservation_is_unsatisfiable_and_why`（它住在
//! `#[cfg(test)]` 里，因此这里用代码形而不是 intra-doc 链接，避免 `cargo doc`
//! 在不在测试面时断链）。
//! 实际执行时 `FINALIZING` 阶段的收尾工作发生在 `Cancelling` 之内，由
//! Stage 7 的 `probe::lifecycle` 用「同一调度态下的两个业务态」表达。

use jpa_domain::diagnostic::DiagnosticPhase;
use jpa_task::TaskState;

/// 业务态 → 调度态（§7.4 的 13 行各一条，读侧兜底的 `UNKNOWN` 无对应）。
///
/// 逐条给依据而不是只给结论，是因为这张表一旦落成代码就会被当成既成事实引用；
/// 后来者要改它必须能看见当初的理由。
///
/// | `DiagnosticPhase` | `TaskState` | 依据 |
/// |---|---|---|
/// | `CREATED` | `Created` | §7.4 第 1 行「已创建」= §6.2「任务创建」 |
/// | `VALIDATING` | `Validating` | §7.4 第 2 行「正在验证」= §6.2「参数与资源校验」 |
/// | `WAITING_AUTHORIZATION` | `Queued` | 调度器没有「等待授权」态；`Queued` 是它唯一的「已受理、尚未取得执行资源」档 |
/// | `READY` | `Scheduled` | §7.4「可以执行」= §6.2「已获得执行资源」 |
/// | `RUNNING` | `Running` | 字面同义 |
/// | `COLLECTING` | `Running` | §7.3 里 `RUNNING → COLLECTING` 是细分而非新档；调度器不区分「已开始」与「正在取数」 |
/// | `STOPPING` | `Cancelling` | §6.2「正在安全停止」与 §7.4「正在停止」是同一件事的两种写法 |
/// | `FINALIZING` | `Running` | §7.4「正在整理结果」仍在占用执行资源，落到 `Completed` 会把未完成读成完成 |
/// | `SUCCEEDED` | `Completed` | §6.2 终态「已完成」 |
/// | `PARTIAL` | `Completed` | 调度器无「部分成功」档；**部分性由 `confidence` 承载**（P6 的 `confidence_limit` 口径），而不是由调度态承载 |
/// | `FAILED` | `Failed` | 字面同义 |
/// | `REJECTED` | `Rejected` | §7.4「不允许执行」= §6.2「任务被拒绝」 |
/// | `CANCELLED` | `Cancelled` | 字面同义 |
///
/// `PARTIAL → Completed` 是本表最容易被判错的一行。把它改映射成 `Failed` 会更
/// 「信息无损」吗？不会——`Failed` 在 §6.2 里是「执行失败」，而 §7.4 的 PARTIAL
/// 明写「部分成功」，两者结论方向相反。真正的部分性信息在
/// `DiagnosticTask::confidence`（`domain::diagnostic`），那里已有类型承载。
const PHASE_TO_TASK: [(DiagnosticPhase, TaskState); 13] = [
    (DiagnosticPhase::Created, TaskState::Created),
    (DiagnosticPhase::Validating, TaskState::Validating),
    (DiagnosticPhase::WaitingAuthorization, TaskState::Queued),
    (DiagnosticPhase::Ready, TaskState::Scheduled),
    (DiagnosticPhase::Running, TaskState::Running),
    (DiagnosticPhase::Collecting, TaskState::Running),
    (DiagnosticPhase::Stopping, TaskState::Cancelling),
    (DiagnosticPhase::Finalizing, TaskState::Running),
    (DiagnosticPhase::Succeeded, TaskState::Completed),
    (DiagnosticPhase::Partial, TaskState::Completed),
    (DiagnosticPhase::Failed, TaskState::Failed),
    (DiagnosticPhase::Rejected, TaskState::Rejected),
    (DiagnosticPhase::Cancelled, TaskState::Cancelled),
];

/// 双向映射共用的失败分类。
///
/// 分三态而不是返回布尔，是因为调用方要能区分两件完全不同的事：
/// 「这个调度态压根不在诊断的可达集里」与「这个调度态有诊断原像但不止一个」。
/// 前者说明映射缺项（要改本表），后者说明映射是有意的多对一（要回读业务态字段）。
/// 合并成一格就会让 Stage 7 在 `Running` 上去「修复」一张本来正确的表。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhaseMappingError {
    /// 该业务态不在 §7.4 的 13 行里（只可能是读侧兜底的 `UNKNOWN`）
    PhaseNotInSpec,
    /// 该调度态对应**多个**业务态，反向映射不可判
    Ambiguous(TaskState),
    /// 该调度态在本表里没有业务态原像
    NoPreimage(TaskState),
}

/// 反向映射的失败分类（[`PhaseMappingError`] 去掉反向永远产不出的那一格）。
///
/// 单独立一枚而不是复用三值版，是为了让**穷尽匹配成为编译期保证**：若共用三值
/// 枚举，`to_diagnostic_phase` 的调用方就得写一条永远走不到的分支，而那条分支
/// 只能以 `panic!`/`unreachable!` 收尾——正是计划 §Stage 2 禁止的兜底写法。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReversePhaseError {
    /// 该调度态对应多个业务态
    Ambiguous(TaskState),
    /// 该调度态无业务态原像
    NoPreimage(TaskState),
}

/// `TaskState` 的规范标签。
///
/// 为什么不借 `Debug` 或 serde：`format!("{state:?}")` 输出 Rust 变体名
/// （`Cancelling`），而 §6.2 与落库列用的是 SCREAMING_SNAKE_CASE
/// （`CANCELLING`）。本 crate 不引 `serde_json`（计划 §Stage 1 的依赖表未给它），
/// 所以这里手写 13 格——写全而不是留 `_`，是为了让 `jpa-task` 将来加态时
/// 这里编译失败而不是悄悄落进兜底文案。
#[must_use]
pub fn task_state_label(state: TaskState) -> &'static str {
    match state {
        TaskState::Created => "CREATED",
        TaskState::Validating => "VALIDATING",
        TaskState::Rejected => "REJECTED",
        TaskState::Queued => "QUEUED",
        TaskState::Scheduled => "SCHEDULED",
        TaskState::Running => "RUNNING",
        TaskState::Paused => "PAUSED",
        TaskState::Cancelling => "CANCELLING",
        TaskState::Cancelled => "CANCELLED",
        TaskState::Completed => "COMPLETED",
        TaskState::Failed => "FAILED",
        TaskState::Interrupted => "INTERRUPTED",
        TaskState::Recoverable => "RECOVERABLE",
    }
}

impl PhaseMappingError {
    /// 人读说明（报告与 CLI 错误输出共用一份措辞）。
    #[must_use]
    pub fn explain(self) -> String {
        match self {
            PhaseMappingError::PhaseNotInSpec => {
                "诊断业务态不在 JPA-05-001 §7.4 的 13 行内（读侧兜底值），无法映射到调度状态"
                    .to_owned()
            }
            PhaseMappingError::Ambiguous(state) => format!(
                "调度状态 {} 有多个诊断业务态原像，反向映射不可判——必须回读 DiagnosticTask.phase",
                task_state_label(state)
            ),
            PhaseMappingError::NoPreimage(state) => format!(
                "调度状态 {} 不在诊断任务的可达集内（本表未覆盖该调度态）",
                task_state_label(state)
            ),
        }
    }
}

impl ReversePhaseError {
    /// 提升为双向共用的分类。
    #[must_use]
    pub const fn escalate(self) -> PhaseMappingError {
        match self {
            ReversePhaseError::Ambiguous(state) => PhaseMappingError::Ambiguous(state),
            ReversePhaseError::NoPreimage(state) => PhaseMappingError::NoPreimage(state),
        }
    }
}

/// 正向映射：业务态 → 调度态；`None` 只可能是 `UNKNOWN`。
#[must_use]
pub fn to_task_state(phase: DiagnosticPhase) -> Option<TaskState> {
    PHASE_TO_TASK
        .iter()
        .find(|(from, _)| *from == phase)
        .map(|(_, to)| *to)
}

/// 某调度态的业务态原像条数（0 / 1 / 2 / 3）。
#[must_use]
pub fn preimage_count(state: TaskState) -> usize {
    PHASE_TO_TASK.iter().filter(|(_, to)| *to == state).count()
}

/// 反向映射：调度态 → 业务态，仅在原像唯一时成功。
#[must_use = "反向映射是有意的部分函数：Running/Completed 不唯一，Paused/Interrupted/Recoverable 无原像"]
pub fn to_diagnostic_phase(state: TaskState) -> Result<DiagnosticPhase, ReversePhaseError> {
    if preimage_count(state) > 1 {
        return Err(ReversePhaseError::Ambiguous(state));
    }
    PHASE_TO_TASK
        .iter()
        .find(|(_, to)| *to == state)
        .map_or(Err(ReversePhaseError::NoPreimage(state)), |(from, _)| {
            Ok(*from)
        })
}

/// 调度态的本地 newtype（**双向 `TryFrom` 能成立的前提**）。
///
/// 计划 §Stage 2 写的是「双向 `TryFrom`」。但 `impl TryFrom<DiagnosticPhase> for
/// TaskState` 在这张表住的地方**编译不过**：两个类型都来自外部 crate
/// （`jpa-domain` / `jpa-task`），orphan rule（E0117）不允许为两个外部类型实现
/// 外部 trait。把实现挪进任一上游 crate 也不行——`domain` 不得依赖 `jpa-task`
/// （架构守护禁边），反过来会让调度器认识诊断语义。因此按 orphan rule 的标准解法
/// 加一个本地壳：**只需一侧本地即可让两个方向都合法**，因此只有一个 newtype
/// 而不是两个。已登记为偏差 **D-122**。语义零损失：`SchedulerState` 是
/// `TaskState` 的透明包装（`#[repr(transparent)]`、双向 `From`、`Deref`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct SchedulerState(pub TaskState);

impl SchedulerState {
    /// 拆回原始调度态（映射表以外的任何用法都必须先拆）。
    #[must_use]
    pub const fn into_task_state(self) -> TaskState {
        self.0
    }
}

impl From<TaskState> for SchedulerState {
    fn from(state: TaskState) -> Self {
        Self(state)
    }
}

impl From<SchedulerState> for TaskState {
    fn from(state: SchedulerState) -> Self {
        state.0
    }
}

impl std::ops::Deref for SchedulerState {
    type Target = TaskState;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl TryFrom<DiagnosticPhase> for SchedulerState {
    type Error = PhaseMappingError;

    fn try_from(phase: DiagnosticPhase) -> Result<Self, Self::Error> {
        to_task_state(phase)
            .map(Self)
            .ok_or(PhaseMappingError::PhaseNotInSpec)
    }
}

impl TryFrom<SchedulerState> for DiagnosticPhase {
    type Error = PhaseMappingError;

    fn try_from(state: SchedulerState) -> Result<Self, Self::Error> {
        to_diagnostic_phase(state.0).map_err(ReversePhaseError::escalate)
    }
}

/// §7.3 状态图的声明式转录（用于一致性断言，不驱动任何转换）。
///
/// 每项是 `(源, 目标)`，共 16 条——照 §7.3 的 mermaid **逐条抄，不多不少**。
/// `[*] --> CREATED` 与五个 `--> [*]` 不算边（它们是起止记号而非态间转换）。
pub const PHASE_EDGES: [(DiagnosticPhase, DiagnosticPhase); 16] = [
    (DiagnosticPhase::Created, DiagnosticPhase::Validating),
    (DiagnosticPhase::Validating, DiagnosticPhase::Rejected),
    (
        DiagnosticPhase::Validating,
        DiagnosticPhase::WaitingAuthorization,
    ),
    (DiagnosticPhase::Validating, DiagnosticPhase::Ready),
    (
        DiagnosticPhase::WaitingAuthorization,
        DiagnosticPhase::Ready,
    ),
    (
        DiagnosticPhase::WaitingAuthorization,
        DiagnosticPhase::Cancelled,
    ),
    (DiagnosticPhase::Ready, DiagnosticPhase::Running),
    (DiagnosticPhase::Running, DiagnosticPhase::Collecting),
    (DiagnosticPhase::Running, DiagnosticPhase::Stopping),
    (DiagnosticPhase::Collecting, DiagnosticPhase::Finalizing),
    (DiagnosticPhase::Collecting, DiagnosticPhase::Stopping),
    (DiagnosticPhase::Stopping, DiagnosticPhase::Finalizing),
    (DiagnosticPhase::Finalizing, DiagnosticPhase::Succeeded),
    (DiagnosticPhase::Finalizing, DiagnosticPhase::Partial),
    (DiagnosticPhase::Finalizing, DiagnosticPhase::Failed),
    (DiagnosticPhase::Finalizing, DiagnosticPhase::Cancelled),
];

/// 本表的合法配对全集大小（13 个 SPEC 态各一条，`UNKNOWN` 无）。
pub const LEGAL_PAIR_COUNT: usize = 13;

#[cfg(test)]
mod tests {
    use super::*;

    /// 全排列点名：`14 phase × 13 TaskState = 182` 格里，合法子集恰为 13 格，
    /// 且**逐格手写**而不是循环生成——循环会把「某格本不该合法」这件事藏起来。
    #[test]
    fn wp_p7_011_phase_task_state_matrix_names_the_legal_subset() {
        // 13 条合法格（逐条点名）。
        let named = [
            (DiagnosticPhase::Created, TaskState::Created),
            (DiagnosticPhase::Validating, TaskState::Validating),
            (DiagnosticPhase::WaitingAuthorization, TaskState::Queued),
            (DiagnosticPhase::Ready, TaskState::Scheduled),
            (DiagnosticPhase::Running, TaskState::Running),
            (DiagnosticPhase::Collecting, TaskState::Running),
            (DiagnosticPhase::Stopping, TaskState::Cancelling),
            (DiagnosticPhase::Finalizing, TaskState::Running),
            (DiagnosticPhase::Succeeded, TaskState::Completed),
            (DiagnosticPhase::Partial, TaskState::Completed),
            (DiagnosticPhase::Failed, TaskState::Failed),
            (DiagnosticPhase::Rejected, TaskState::Rejected),
            (DiagnosticPhase::Cancelled, TaskState::Cancelled),
        ];
        assert_eq!(named.len(), LEGAL_PAIR_COUNT);
        for (phase, state) in named {
            assert_eq!(
                to_task_state(phase),
                Some(state),
                "{phase:?} 必须映射到 {:?}",
                state
            );
        }

        // 全排列：真值格数必须恰等于点名数，多一个都判红。
        let mut trues = 0_usize;
        for phase in DiagnosticPhase::ALL {
            for state in TaskState::ALL {
                if to_task_state(phase) == Some(state) {
                    trues += 1;
                }
            }
        }
        assert_eq!(
            trues, LEGAL_PAIR_COUNT,
            "182 格里出现 {trues} 个合法配对，与点名的 {LEGAL_PAIR_COUNT} 条不符"
        );
        // `Unknown` 一行必须全空。
        assert_eq!(to_task_state(DiagnosticPhase::Unknown), None);
    }

    /// 反向映射：8 格可 `Ok`、2 格不唯一、3 格无原像，13 格逐格有交代。
    #[test]
    fn wp_p7_011_reverse_mapping_is_a_partial_function_not_a_guess() {
        let mut ok = 0_usize;
        let mut ambiguous = 0_usize;
        let mut absent = 0_usize;
        for state in TaskState::ALL {
            match to_diagnostic_phase(state) {
                Ok(_) => ok += 1,
                Err(ReversePhaseError::Ambiguous(_)) => ambiguous += 1,
                Err(ReversePhaseError::NoPreimage(_)) => absent += 1,
            }
        }
        assert_eq!(ok, 8, "8 个调度态有唯一原像");
        // Running(RUNNING/COLLECTING/FINALIZING 三原像) + Completed(SUCCEEDED/PARTIAL 二原像)
        assert_eq!(
            ambiguous, 2,
            "只有 RUNNING 与 COMPLETED 两个调度态存在多原像"
        );
        // Paused / Interrupted / Recoverable 在诊断任务里没有业务态原像。
        assert_eq!(absent, 3, "PAUSED / INTERRUPTED / RECOVERABLE 无诊断原像");
        assert_eq!(
            ok + ambiguous + absent,
            TaskState::ALL.len(),
            "13 个调度态必须逐格有交代"
        );

        // 三个具体点名单独钉住。
        assert_eq!(
            to_diagnostic_phase(TaskState::Running),
            Err(ReversePhaseError::Ambiguous(TaskState::Running))
        );
        assert_eq!(
            to_diagnostic_phase(TaskState::Completed),
            Err(ReversePhaseError::Ambiguous(TaskState::Completed))
        );
        assert_eq!(
            to_diagnostic_phase(TaskState::Interrupted),
            Err(ReversePhaseError::NoPreimage(TaskState::Interrupted))
        );
        assert_eq!(preimage_count(TaskState::Running), 3);
        assert_eq!(preimage_count(TaskState::Completed), 2);
    }

    /// 正向再反向：凡是能回来的，再正映必须落回同一调度态。
    #[test]
    fn wp_p7_011_round_trip_holds_only_where_the_mapping_is_injective() {
        let mut round_trips = 0_usize;
        for phase in DiagnosticPhase::SPEC {
            let state = to_task_state(phase).expect("SPEC 态必有映射");
            // 多原像 / 无原像是本表的**有意设计**而不是缺陷，因此只在
            // 单原像那一侧断言回落——`Err` 分支无需做任何事。
            if let Ok(back) = to_diagnostic_phase(state) {
                // 回得来的必须与原像同侧：只有单原像时才成立。
                assert_eq!(
                    to_task_state(back),
                    Some(state),
                    "{phase:?} → {state:?} → {back:?} 再正映必须回到同一调度态"
                );
                round_trips += 1;
            }
        }
        // 13 个 SPEC 态里有 8 个落在单原像的调度态上（其余 5 个：
        // RUNNING/COLLECTING/FINALIZING 共用 Running，SUCCEEDED/PARTIAL 共用 Completed）。
        assert_eq!(round_trips, 8, "反向可达的业务态数应与单原像调度态数一致");
    }

    /// 终态保序：§7.3 的五个终态必须且只能落到 `TaskState::TERMINAL` 之内。
    #[test]
    fn wp_p7_011_terminal_phases_land_only_in_terminal_task_states() {
        for phase in DiagnosticPhase::SPEC {
            let state = to_task_state(phase).expect("SPEC 态必有映射");
            let is_terminal_state = TaskState::TERMINAL.contains(&state);
            assert_eq!(
                phase.is_terminal(),
                is_terminal_state,
                "{phase:?} 的终态性与 {state:?} 不一致——不一致会让诊断侧认为结束了\
                 而调度侧仍在跑（或反之），取消与超时判定当场失真"
            );
        }
        // PARTIAL 走 Completed 而非 Failed：方向相反的结论不能被调度态翻转。
        assert_eq!(
            to_task_state(DiagnosticPhase::Partial),
            Some(TaskState::Completed)
        );
    }

    /// 本断言**故意不做**边保持，并给出不可满足的具体那条边（见模块头）。
    #[test]
    fn edge_preservation_is_unsatisfiable_and_why() {
        // §7.3 有一条真实边 STOPPING → FINALIZING。
        assert!(PHASE_EDGES.contains(&(DiagnosticPhase::Stopping, DiagnosticPhase::Finalizing)));
        // 但它映射成 Cancelling → Running，而调度器只允许 Cancelling → Cancelled。
        let from = to_task_state(DiagnosticPhase::Stopping).expect("有映射");
        let to = to_task_state(DiagnosticPhase::Finalizing).expect("有映射");
        assert_eq!(from, TaskState::Cancelling);
        assert_eq!(to, TaskState::Running);
        assert!(
            !from.can_transition_to(to),
            "若本断言判红，说明 jpa-task 的状态图新增了 Cancelling→Running，\
             届时应把本用例改成断言可达，并同步模块头与 D-121 的说明"
        );
    }

    /// 双向 `TryFrom`：与裸函数逐格等价，且 `UNKNOWN` 那一格必须报得出来。
    #[test]
    fn phase_mapping_tryfrom_both_directions_match_the_functions() {
        for phase in DiagnosticPhase::ALL {
            // 逐格比对而不是把两边都 map 成 Option：后者会把「函数返回 None」与
            // 「trait 返回 Err」这两件不同的事读成同一件事，而 `UNKNOWN` 那一格
            // 恰恰依赖这个区别。
            match to_task_state(phase) {
                Some(state) => {
                    assert_eq!(
                        SchedulerState::try_from(phase),
                        Ok(SchedulerState(state)),
                        "{phase:?} 的 TryFrom 与 to_task_state 不一致"
                    );
                }
                None => {
                    assert_eq!(
                        SchedulerState::try_from(phase),
                        Err(PhaseMappingError::PhaseNotInSpec),
                        "{phase:?} 只能以 Err 报出去"
                    );
                }
            }
        }

        for state in TaskState::ALL {
            let wrapped = SchedulerState::from(state);
            // Deref 必须透明：包装不改变任何可比性。
            assert_eq!(*wrapped, state);
            assert_eq!(wrapped.into_task_state(), state);
            match to_diagnostic_phase(state) {
                Ok(phase) => assert_eq!(
                    DiagnosticPhase::try_from(wrapped),
                    Ok(phase),
                    "{state:?} 的反向 TryFrom 与 to_diagnostic_phase 不一致"
                ),
                Err(error) => assert_eq!(
                    DiagnosticPhase::try_from(wrapped),
                    Err(error.escalate()),
                    "{state:?} 的反向失败必须 escalate 成同一个分类，而不是多出一套错误码"
                ),
            }
        }
    }

    /// §7.3 的每个非终态都至少有一条出边、每个终态都没有（转录没漏也没多）。
    #[test]
    fn phase_edge_transcript_covers_every_non_terminal_phase() {
        for phase in DiagnosticPhase::SPEC {
            let has_outgoing = PHASE_EDGES.iter().any(|(from, _)| *from == phase);
            if phase.is_terminal() {
                assert!(!has_outgoing, "{phase:?} 是 §7.3 的终态，不该有出边");
            } else {
                assert!(has_outgoing, "{phase:?} 在 §7.3 里应有出边，转录漏了");
            }
            // 边的目标也必须都在 §7.4 的 13 行内。
            for (from, to) in PHASE_EDGES {
                assert!(
                    DiagnosticPhase::SPEC.contains(&to) && DiagnosticPhase::SPEC.contains(&from),
                    "§7.3 的边指向或起自规范外的态"
                );
            }
        }
        // 边数逐字核对：§7.3 的 mermaid 恰 16 条转换。
        assert_eq!(PHASE_EDGES.len(), 16);
        // 转录里不得有重复边（重复会让「可达」判定虚高）。
        let mut pairs: Vec<(DiagnosticPhase, DiagnosticPhase)> = PHASE_EDGES.to_vec();
        pairs.sort_unstable();
        let before = pairs.len();
        pairs.dedup();
        assert_eq!(before, pairs.len(), "PHASE_EDGES 里有重复边");
    }

    /// 标签函数必须覆盖 13 个调度态且互不相同。
    #[test]
    fn task_state_labels_are_thirteen_and_distinct() {
        let mut labels: Vec<&str> = TaskState::ALL
            .iter()
            .copied()
            .map(task_state_label)
            .collect();
        assert_eq!(labels.len(), 13);
        labels.sort_unstable();
        let before = labels.len();
        labels.dedup();
        assert_eq!(before, labels.len(), "两个调度态共用了同一个规范标签");
        // 与 DiagnosticPhase 的标签集合交集恰为 8 个单原像态（同名同义的那批）。
        let shared = TaskState::ALL
            .iter()
            .filter(|state| {
                DiagnosticPhase::SPEC
                    .iter()
                    .any(|phase| phase.label() == task_state_label(**state))
            })
            .count();
        assert_eq!(
            shared, 6,
            "两套词表字面同名的只有 CREATED/VALIDATING/RUNNING/REJECTED/FAILED/CANCELLED 六个"
        );
    }
}
