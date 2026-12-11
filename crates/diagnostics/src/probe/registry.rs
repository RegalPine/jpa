//! `probe::registry` —— 探针状态台账（`JPA-05-002 §19.1` 的 `probe/registry.rs`）。
//!
//! 本模块是**唯一**持有探针状态的地方。理由不是洁癖：`JPA-05-002 §17.5` 的幂等实验
//! 要求「同一个探针被重复 stop 两次，第二次必须是空操作而不是报错」，而只要状态
//! 分散在 selector / lifecycle / agent 三处，幂等就只能靠各处的口头约定维持。
//!
//! # 状态机
//!
//! [`ProbeState`] 的 8 个取值之间是一张**显式列出的边表**（[`LEGAL_EDGES`]），不是
//! 「先试了再说」的隐式判断。三条硬规则：
//!
//! 1. **同态请求 = 幂等**（[`StateChange::AlreadyAt`]，不报错）——§17.5 幂等实验的正例；
//! 2. **未列出的边 = 非法**（[`StateChange::Illegal`]，由 [`ProbeRegistry::set_state`]
//!    转成 `ExitCode::UnknownState` 的错误）——反证「ACTIVE 直接跳到 REMOVED」这类
//!    跳过 stop 的形状必须判红；
//! 3. `Removed` 是唯一终态，`Unknown` 既不入也不出（它只表示台账读不回）。
//!
//! # 为什么台账不做「删除即忘记」
//!
//! [`ProbeRegistry::reap`] 只回收 `Removed` 的条目。若在 `Active` 状态就把条目删掉，
//! [`super::probe::ProbeRemovalResult::residual_events`]（移除后 agent 仍报出的残留事件数）
//! 就没有落点——「探针已经没了」与「探针没了但事件还在流」是两件事，只有前者被记录
//! 时报告会把泄漏写成干净。

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::MutexGuard;

use jpa_kernel::{ExitCode, JpaError};

use super::probe::{MethodProbe, ProbeId, ProbeState};
use crate::TraceError;

/// 一次状态请求的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateChange {
    /// 真的发生了转移
    Applied {
        /// 原状态
        from: ProbeState,
        /// 新状态
        to: ProbeState,
    },
    /// 已经在目标状态：**幂等空操作，不是错误**（§17.5）
    AlreadyAt(ProbeState),
    /// 边表未列出，拒绝转移
    Illegal {
        /// 原状态
        from: ProbeState,
        /// 请求的目标状态
        to: ProbeState,
    },
}

impl StateChange {
    /// 是否为「什么都没变」。
    #[must_use]
    pub const fn is_noop(&self) -> bool {
        matches!(self, Self::AlreadyAt(_))
    }

    /// 是否为非法转移。
    #[must_use]
    pub const fn is_illegal(&self) -> bool {
        matches!(self, Self::Illegal { .. })
    }
}

/// 一条台账记录：探针本身 + 它走过的状态序列。
///
/// `history` 与 `probe.state` 必须同源（最后一条即当前态），因此两者都由
/// [`ProbeRegistry`] 内部维护，不对外暴露可变引用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeEntry {
    /// 探针声明（`state` 字段是当前态的权威副本）
    pub probe: MethodProbe,
    /// 状态历史：`(状态, 发生时刻毫秒)`，按时间递增
    pub history: Vec<(ProbeState, i64)>,
}

impl ProbeEntry {
    /// 当前状态。
    #[must_use]
    pub fn state(&self) -> ProbeState {
        self.probe.state
    }

    /// 该探针是否被成功装载过（`INSTALLED`/`ACTIVE`/`STOPPED`/`REMOVED` 都算）。
    #[must_use]
    pub fn was_installed(&self) -> bool {
        self.history
            .iter()
            .any(|(state, _)| matches!(state, ProbeState::Installed))
    }

    /// 是否从未产生过事件（结构性不支持或压根没装过）。
    #[must_use]
    pub fn never_produced(&self) -> bool {
        !self
            .history
            .iter()
            .any(|(state, _)| *state == ProbeState::Active)
    }
}

/// declare 的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclareOutcome {
    /// 新建了一条记录
    Created,
    /// 同一次意图已在台账里（`ProbeId` 由意图推导，因此重复 declare 必然是这条）
    AlreadyPresent,
}

/// `Active` 之外还允许再激活的状态集合（供 lifecycle 判定用）。
const REACTIVATABLE: [ProbeState; 2] = [ProbeState::Installed, ProbeState::Stopped];

/// 合法转移边表（**逐条列出**，[`ProbeRegistry::edge_count`] 与表长度同源；
/// 条数由用例钉住：加边必须同时加反证）。
///
/// 正在产事件的探针不得直接跳 `REMOVED`（必须先 stop），所以表里没有
/// `Active → Removed` 这一条：跳过停止的移除会让残留事件无人认领。
///
/// `(from, to)` 未出现在表里即非法。表里没有 `Removed → *`：唯一终态。
/// 表里也没有任何 `Unknown`：兜底态不可达、不可出。
const LEGAL_EDGES: [(ProbeState, ProbeState); 16] = [
    // 声明之后的四条去路
    (ProbeState::Declared, ProbeState::Installed),
    (ProbeState::Declared, ProbeState::Unsupported),
    (ProbeState::Declared, ProbeState::Failed),
    (ProbeState::Declared, ProbeState::Removed),
    // 装载之后
    (ProbeState::Installed, ProbeState::Active),
    (ProbeState::Installed, ProbeState::Stopped),
    (ProbeState::Installed, ProbeState::Failed),
    (ProbeState::Installed, ProbeState::Removed),
    // 激活之后（注意没有 `Active → Installed`：回到装载态没有语义）
    (ProbeState::Active, ProbeState::Stopped),
    (ProbeState::Active, ProbeState::Failed),
    // 停止之后可以再起来，也可以移除
    (ProbeState::Stopped, ProbeState::Active),
    (ProbeState::Stopped, ProbeState::Failed),
    (ProbeState::Stopped, ProbeState::Removed),
    // 失败可重试；重试成功的形状就是 Failed → Installed
    (ProbeState::Failed, ProbeState::Installed),
    (ProbeState::Failed, ProbeState::Removed),
    // 不支持也要走移除，才能把条目从台账回收
    (ProbeState::Unsupported, ProbeState::Removed),
];

/// 判断 `from → to` 是否为合法边（纯函数，独立于台账，便于用例直接压边界）。
#[must_use]
pub fn is_legal(from: ProbeState, to: ProbeState) -> bool {
    let mut index = 0;
    while index < LEGAL_EDGES.len() {
        let (left, right) = LEGAL_EDGES[index];
        if left == from && right == to {
            return true;
        }
        index += 1;
    }
    false
}

/// 探针台账。内部锁 + `BTreeMap`（按 probe id 有序，快照可直接进报告不需再排序）。
#[derive(Debug, Default)]
pub struct ProbeRegistry {
    entries: Mutex<BTreeMap<String, ProbeEntry>>,
}

impl ProbeRegistry {
    /// 空台账。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 边表长度（用例用它断言「边是数过的」，防止后来者加边不加用例）。
    #[must_use]
    pub const fn edge_count() -> usize {
        LEGAL_EDGES.len()
    }

    /// 登记一个探针声明。重复登记同一次意图返回 [`DeclareOutcome::AlreadyPresent`]
    /// 且**不覆盖**既有状态与历史（覆盖会让正在跑的探针瞬间回到 `DECLARED`）。
    pub fn declare(&self, probe: MethodProbe) -> DeclareOutcome {
        let mut guard = self.lock();
        if guard.contains_key(probe.id.as_str()) {
            return DeclareOutcome::AlreadyPresent;
        }
        let entry = ProbeEntry {
            history: vec![(probe.state, probe.updated_at_millis)],
            probe,
        };
        guard.insert(entry.probe.id.as_str().to_string(), entry);
        DeclareOutcome::Created
    }

    /// 请求转移。返回 [`StateChange`]，**非法转移不 panic、也不静默忽略**：
    /// 调用方必须能把 `Illegal` 变成拒绝（lifecycle 走
    /// [`crate::SafetyElement::SafeStop`]）。
    pub fn set_state(&self, probe_id: &ProbeId, to: ProbeState, now_millis: i64) -> StateChange {
        let mut guard = self.lock();
        let Some(entry) = guard.get_mut(probe_id.as_str()) else {
            return StateChange::Illegal {
                from: ProbeState::Unknown,
                to,
            };
        };
        let from = entry.probe.state;
        if from == to {
            return StateChange::AlreadyAt(from);
        }
        if !is_legal(from, to) {
            return StateChange::Illegal { from, to };
        }
        entry.probe.state = to;
        entry.probe.updated_at_millis = now_millis;
        entry.history.push((to, now_millis));
        StateChange::Applied { from, to }
    }

    /// 记录装载器给出的说明（不支持原因 / 失败原因），不改状态。
    ///
    /// 单独开一条口子是因为 `Unsupported` 的**依据文本**必须落台账：只有状态没有
    /// 依据，报告里就写不出「为什么这个类不能追」（`JPA-05-002 §11` 要求显式 UNSUPPORTED）。
    pub fn note(&self, probe_id: &ProbeId, note: impl Into<String>) -> bool {
        let mut guard = self.lock();
        match guard.get_mut(probe_id.as_str()) {
            Some(entry) => {
                entry.probe.notes = Some(note.into());
                true
            }
            None => false,
        }
    }

    /// 记录支持度结论。与 [`Self::note`] 同理：`grade` 必须由探测/装载结果写入，
    /// 不得在 declare 时猜。
    pub fn set_grade(
        &self,
        probe_id: &ProbeId,
        grade: jpa_domain::capability::SupportGrade,
    ) -> bool {
        let mut guard = self.lock();
        match guard.get_mut(probe_id.as_str()) {
            Some(entry) => {
                entry.probe.grade = grade;
                true
            }
            None => false,
        }
    }

    /// 取一条记录的副本。
    pub fn entry(&self, probe_id: &ProbeId) -> Option<ProbeEntry> {
        self.lock().get(probe_id.as_str()).cloned()
    }

    /// 当前态是否等于给定值（不存在视为 `false`，**不当成已停止**）。
    pub fn is_at(&self, probe_id: &ProbeId, state: ProbeState) -> bool {
        self.lock()
            .get(probe_id.as_str())
            .is_some_and(|entry| entry.probe.state == state)
    }

    /// 台账条数。
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// 台账是否为空。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 状态快照：`probe id → 当前态`（按 id 有序）。
    pub fn snapshot(&self) -> BTreeMap<String, ProbeState> {
        self.lock()
            .iter()
            .map(|(id, entry)| (id.clone(), entry.probe.state))
            .collect()
    }

    /// 按状态计数（报告面：`ACTIVE` 几条、`UNSUPPORTED` 几条一目了然）。
    #[must_use]
    pub fn counts_by_state(&self) -> Vec<(ProbeState, usize)> {
        let guard = self.lock();
        ProbeState::ALL
            .into_iter()
            .map(|state| {
                (
                    state,
                    guard
                        .values()
                        .filter(|entry| entry.probe.state == state)
                        .count(),
                )
            })
            .collect()
    }

    /// 仍在产生事件的探针（§17.5「安全停止」实验的清点对象）。
    pub fn producing(&self) -> Vec<ProbeId> {
        self.lock()
            .iter()
            .filter(|(_, entry)| entry.probe.state.is_producing())
            .map(|(id, _)| ProbeId::new(id.clone()))
            .collect()
    }

    /// 可以安全回收的探针：仅 `Removed` 且 agent 侧已无残留。
    ///
    /// 非法时返回 `Err`，错误按 [`crate::SafetyElement::SafeStop`] 分类——
    /// 「台账还挂着 ACTIVE 就删记录」是安全停止的反面教材，必须判红。
    pub fn reap(&self, probe_id: &ProbeId) -> Result<Option<ProbeEntry>, TraceError> {
        let mut guard = self.lock();
        let Some(entry) = guard.get(probe_id.as_str()) else {
            return Ok(None);
        };
        let state = entry.probe.state;
        if state != ProbeState::Removed {
            return Err(illegal_transition(state, ProbeState::Removed));
        }
        Ok(guard.remove(probe_id.as_str()))
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, ProbeEntry>> {
        //  poisoned 只可能来自本模块内部的一次 panic；此时台账已不可信，
        // 与其继续写不如直接判错（into_inner 会把损坏的状态当成有效数据）。
        self.entries.lock().unwrap_or_else(|poisoned| {
            panic!("probe registry 内部锁损坏，台账不可信：{}", poisoned)
        })
    }
}

/// 把非法转移变成拒绝。`UnknownState`（退出码 18）是 `JPA-06-002 §23.1` 里
/// 「状态机走到了没定义的形状」那一档，不用 `PermissionDenied`：用户补救动作
/// 不是「去申请权限」而是「按合法顺序重发指令」。
fn illegal_transition(from: ProbeState, to: ProbeState) -> TraceError {
    JpaError::internal_failure(format!(
        "探针状态非法转移：{} → {}（只允许 {} 中列出的边，同态请求视为幂等）",
        from.label(),
        to.label(),
        ProbeRegistry::edge_count()
    ))
    .with_exit_code(ExitCode::UnknownState)
    .with_operation("diagnostics.probe.registry")
}

/// `REACTIVATABLE` 的对外视图（lifecycle 用它决定 activate 是否放行）。
#[must_use]
pub const fn reactivatable_states() -> &'static [ProbeState; REACTIVATABLE.len()] {
    &REACTIVATABLE
}

/// 便于测试与错误构造：把 `Illegal` 转成拒绝。
impl StateChange {
    /// 非法转移转拒绝；其余情形返回 `Ok(())`。
    pub fn into_result(self) -> Result<(), TraceError> {
        match self {
            Self::Illegal { from, to } => Err(illegal_transition(from, to)),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::probe::SamplingStrategy;
    use super::*;
    use crate::target::JvmTarget;
    use jpa_domain::class::ClassIdentity;
    use jpa_domain::method::MethodIdentity;
    use jpa_kernel::JvmInstanceId;
    use jpa_security::EnvironmentLevel;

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

    #[test]
    fn the_edge_table_is_counted_and_has_one_terminal_state() {
        assert_eq!(ProbeRegistry::edge_count(), LEGAL_EDGES.len());
        assert_eq!(
            ProbeRegistry::edge_count(),
            16,
            "边是数过的：多一条边就等于多一种合法形状，必须同时多一条反证"
        );
        assert!(
            !LEGAL_EDGES
                .iter()
                .any(|(from, _)| *from == ProbeState::Removed),
            "Removed 是唯一终态，不得有任何去路"
        );
        assert!(
            !LEGAL_EDGES
                .iter()
                .any(|(from, to)| *from == ProbeState::Unknown || *to == ProbeState::Unknown),
            "兜底态既不入也不出"
        );
        // 自环不在表里：同态请求走 AlreadyAt 分支，不占边的名额。
        for state in ProbeState::ALL {
            assert!(!is_legal(state, state), "{state:?} 自环不得是合法边");
        }
    }

    #[test]
    fn declaring_the_same_intent_twice_does_not_reset_state() {
        let registry = ProbeRegistry::new();
        let one = probe("createOrder");
        assert_eq!(registry.declare(one.clone()), DeclareOutcome::Created);
        registry
            .set_state(&one.id, ProbeState::Installed, 2_000)
            .into_result()
            .expect("合法边");
        // 第二次 declare 带的是刚声明的 DECLARED 状态；若被接受，正在跑的探针会倒退。
        assert_eq!(
            registry.declare(one.clone()),
            DeclareOutcome::AlreadyPresent
        );
        let entry = registry.entry(&one.id).expect("记录在案");
        assert_eq!(entry.state(), ProbeState::Installed);
        assert_eq!(entry.history.len(), 2, "历史不得被重复 declare 改写");
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn a_repeated_stop_is_idempotent_not_an_error() {
        // §17.5 幂等实验的最小形状：第二次 stop 必须是空操作。
        let registry = ProbeRegistry::new();
        let one = probe("pay");
        registry.declare(one.clone());
        for state in [
            ProbeState::Installed,
            ProbeState::Active,
            ProbeState::Stopped,
        ] {
            registry
                .set_state(&one.id, state, 3_000)
                .into_result()
                .expect("声明→装载→激活→停止 全为合法边");
        }
        assert_eq!(
            registry.set_state(&one.id, ProbeState::Stopped, 4_000),
            StateChange::AlreadyAt(ProbeState::Stopped)
        );
        assert_eq!(
            registry.entry(&one.id).expect("在案").history.len(),
            4,
            "幂等不得留痕"
        );
    }

    #[test]
    fn skipping_stop_before_removal_is_rejected() {
        // 反证：ACTIVE 直接跳 REMOVED 会让「移除后残留事件」无人认领。
        let registry = ProbeRegistry::new();
        let one = probe("ship");
        registry.declare(one.clone());
        registry
            .set_state(&one.id, ProbeState::Installed, 1)
            .into_result()
            .expect("装载");
        registry
            .set_state(&one.id, ProbeState::Active, 2)
            .into_result()
            .expect("激活");
        let change = registry.set_state(&one.id, ProbeState::Removed, 3);
        assert!(change.is_illegal(), "ACTIVE → REMOVED 不在边表里");
        let err = change.into_result().expect_err("必须判红");
        assert_eq!(err.kind(), jpa_kernel::ErrorKind::InternalFailure);
        assert_eq!(err.exit_code(), ExitCode::UnknownState);
        assert_eq!(
            registry.entry(&one.id).expect("在案").state(),
            ProbeState::Active,
            "拒绝不得改状态"
        );
    }

    #[test]
    fn an_unknown_probe_id_is_reported_as_illegal_not_as_stopped() {
        // 台账里没这条 = 不能当成「已经停了」，否则 remove 会假装成功。
        let registry = ProbeRegistry::new();
        let ghost = ProbeId::new("not-in-the-registry");
        assert!(matches!(
            registry.set_state(&ghost, ProbeState::Stopped, 1),
            StateChange::Illegal {
                from: ProbeState::Unknown,
                ..
            }
        ));
        assert!(!registry.is_at(&ghost, ProbeState::Removed));
        assert_eq!(registry.reap(&ghost).expect("不存在不是错误"), None);
    }

    #[test]
    fn a_retry_after_failure_reuses_the_same_entry() {
        let registry = ProbeRegistry::new();
        let one = probe("retryable");
        registry.declare(one.clone());
        registry
            .set_state(&one.id, ProbeState::Failed, 10)
            .into_result()
            .expect("Declared → Failed");
        registry.note(&one.id, "装载失败：agent 未应答");
        assert!(
            registry.note(&one.id, "装载失败：agent 未应答"),
            "note 必须落在已登记的探针上"
        );
        registry
            .set_state(&one.id, ProbeState::Installed, 20)
            .into_result()
            .expect("Failed → Installed 是合法重试边");
        let entry = registry.entry(&one.id).expect("在案");
        assert_eq!(
            entry.history,
            vec![
                (ProbeState::Declared, 1_000),
                (ProbeState::Failed, 10),
                (ProbeState::Installed, 20),
            ]
        );
        assert!(entry.was_installed());
        assert!(entry.never_produced());
        assert_eq!(entry.probe.notes.as_deref(), Some("装载失败：agent 未应答"));
    }

    #[test]
    fn unsupported_still_has_to_be_removed_before_it_can_be_reaped() {
        let registry = ProbeRegistry::new();
        let one = probe("no_debug_info");
        registry.declare(one.clone());
        registry
            .set_state(&one.id, ProbeState::Unsupported, 5)
            .into_result()
            .expect("Declared → Unsupported");
        assert_eq!(
            registry
                .reap(&one.id)
                .expect_err("未移除不得回收")
                .exit_code(),
            ExitCode::UnknownState,
            "结构性不支持也必须走移除，才能把残留披露清楚"
        );
        registry
            .set_state(&one.id, ProbeState::Removed, 6)
            .into_result()
            .expect("Unsupported → Removed");
        assert!(registry.reap(&one.id).expect("可回收").is_some());
        assert!(registry.is_empty());
    }

    #[test]
    fn the_inventory_of_producing_probes_is_exact() {
        // 安全停止实验要逐个清点仍在产生事件的探针，漏一条就是「说停了其实没停」。
        let registry = ProbeRegistry::new();
        let mut ids = Vec::new();
        for (index, name) in ["a", "b", "c"].into_iter().enumerate() {
            let one = probe(name);
            ids.push(one.id.clone());
            registry.declare(one);
            registry
                .set_state(&ids[index], ProbeState::Installed, 1)
                .into_result()
                .expect("装载");
            registry
                .set_state(&ids[index], ProbeState::Active, 2)
                .into_result()
                .expect("激活");
        }
        registry
            .set_state(&ids[1], ProbeState::Stopped, 3)
            .into_result()
            .expect("停一个");
        let producing = registry.producing();
        assert_eq!(
            producing,
            vec![ids[0].clone(), ids[2].clone()],
            "只列出真在产事件的"
        );
        let counts = registry
            .counts_by_state()
            .into_iter()
            .filter(|(_, count)| *count > 0)
            .collect::<Vec<_>>();
        assert_eq!(
            counts,
            vec![(ProbeState::Active, 2), (ProbeState::Stopped, 1)],
            "按态计数：非零项按 ProbeState::ALL 的顺序给出 (状态, 条数)"
        );
    }

    #[test]
    fn grade_is_only_written_by_the_probe_result() {
        let registry = ProbeRegistry::new();
        let one = probe("graded");
        registry.declare(one.clone());
        assert_eq!(
            one.grade,
            jpa_domain::capability::SupportGrade::Unknown,
            "declare 时不得猜支持度"
        );
        assert!(registry.set_grade(&one.id, jpa_domain::capability::SupportGrade::Supported));
        assert_eq!(
            registry.entry(&one.id).expect("在案").probe.grade,
            jpa_domain::capability::SupportGrade::Supported
        );
        assert!(
            !registry.set_grade(
                &ProbeId::new("ghost"),
                jpa_domain::capability::SupportGrade::Supported
            ),
            "给不存在的探针写结论必须可见地失败"
        );
    }

    #[test]
    fn the_snapshot_is_ordered_and_keys_are_the_derived_intent() {
        let registry = ProbeRegistry::new();
        for name in ["zeta", "alpha"] {
            registry.declare(probe(name));
        }
        let snapshot = registry.snapshot();
        let tails: Vec<String> = snapshot
            .keys()
            .map(|key| key.rsplit('#').next().unwrap_or_default().to_string())
            .collect();
        assert_eq!(
            tails,
            vec!["alpha()V", "zeta()V"],
            "台账按推导出的探针标识有序，快照可直接进报告不需再排"
        );
        assert_eq!(
            snapshot.values().copied().collect::<Vec<_>>(),
            vec![ProbeState::Declared, ProbeState::Declared],
            "快照是副本：读它不会改台账"
        );
        assert_eq!(registry.len(), 2);
    }
}
