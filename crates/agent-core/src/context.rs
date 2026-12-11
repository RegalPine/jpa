//! 会话与上下文治理（JPA-01-013 §9，JPA-09-005 WP-P9-001）。
//!
//! # 本层只回答两件事
//!
//! 1. **上下文全不全**（§9.2）：不全时的出口只有规范给的两条——*询问用户*
//!    或 *说明限制*。本模块**没有任何**「补默认值 / 猜测目标 / 造一条占位事实」
//!    的 API，因为 §9.2 末句把自行构造数据判为违规，而这类违规恰恰最容易被
//!    「先跑通再说」的实现方式顺手引入。测试
//!    测试 `completeness_never_fabricates_a_substitute` 钉住这一点。
//! 2. **会话态怎么走**（§22.2）：[`SessionLedger`] 是唯一的推进入口，所有推进
//!    都过 [`PlanStatus::can_transition_to`]；高风险计划落地时**必须**停在
//!    [`PlanStatus::ApprovalPending`]（O9：审批永不自执行）。
//!
//! # 为什么没有持久化
//!
//! 入口文档 **D-307**（C3）与 **D-315**（O8）的复用裁定：调查态落
//! `diagnostic_session`/`diagnostic_task`，执行事实落
//! `capability_execution`/`skill_execution`，本模块刻意**不建第二张会话表**，
//! 因此 [`SessionLedger`] 是运行期台账（Desktop 与 CLI 各自持有，跨进程真源在
//! 既有表）。这也是 `agent-core → storage` 禁边（守护
//! `agent_crates_never_reach_storage`）能成立的前提。

use jpa_domain::agent::{
    AgentContext, AgentSession, AutonomyLevel, ContextFact, ContextSlot, ContextTrust, PlanStatus,
    TaskPlan,
};
use jpa_kernel::Timestamp;

/// 当前目标指纹：§9.3 末句要求继承历史上下文时复核的三件事（目标 JVM、时间窗口、
/// 数据版本）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetFingerprint {
    /// 当前目标 JVM 实例标识
    pub jvm_instance_id: Option<String>,
    /// 当前时间窗口（epoch 毫秒）
    pub window: Option<(i64, i64)>,
    /// 当前数据版本（数据集 ID / dump 版本 / 构建号）
    pub data_version: Option<String>,
}

impl TargetFingerprint {
    /// 一条继承而来的事实是否仍然适用。
    ///
    /// 判据是**值比对**而不是时间比对：继承事实的 `value` 记录的是当时绑定的
    /// 目标标识（`jvm-42` / `2026-11-22T10:00Z..10:05Z` / `dataset-001`），目标
    /// 一旦更换，同一条推断就不能再被当作前提。三个维度全部不匹配时才算过期，
    /// 少一条都放过——把「规范没要求」的维度也纳入过期判定会让可用的历史失效。
    #[must_use]
    pub fn still_applies_to(&self, fact: &ContextFact) -> bool {
        if fact.trust != ContextTrust::Inherited {
            return true;
        }
        let Some(current) = self.slot_value(fact.slot) else {
            // 当前侧没有该维度的信息 ⇒ 无从复核，按「仍适用」处理并由调用方
            // 在限制披露里说明：凭空判过期会让一次正常的会话被误关。
            return true;
        };
        current.as_deref().is_none_or(|value| fact.value == value)
    }

    /// 按投影取当前指纹的对应维度。
    fn slot_value(&self, slot: ContextSlot) -> Option<Option<String>> {
        match slot {
            ContextSlot::Target => self
                .jvm_instance_id
                .as_ref()
                .map(|value| Some(value.clone())),
            ContextSlot::Analysis => self
                .window
                .map(|(start, end)| Some(format!("{start}..{end}"))),
            ContextSlot::Asset => self.data_version.as_ref().map(|value| Some(value.clone())),
            ContextSlot::User | ContextSlot::Session | ContextSlot::Execution => None,
        }
    }
}

/// 一条缺失上下文及其两条出口（§9.2 末句）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingContext {
    /// 所属投影
    pub slot: ContextSlot,
    /// 缺失的键
    pub key: &'static str,
    /// 出口一：向用户询问（可直接展示的问句）
    pub question: String,
    /// 出口二：说明限制（不询问时给用户的交代）
    pub limitation: String,
}

/// 上下文完整性判定（§9.2）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompletenessVerdict {
    /// 必需上下文齐备
    Complete,
    /// 有缺失项（附全部缺失清单）
    Missing {
        /// 被检查的任务
        task: String,
        /// 缺失清单（顺序与 §9.2 检查表一致）
        missing: Vec<MissingContext>,
    },
    /// 任务不在 §9.2 检查表内：规范没有为它定义必需上下文
    UnknownTask {
        /// 未知任务名
        task: String,
    },
}

impl CompletenessVerdict {
    /// 是否可以直接进入规划（`Complete` 之外一律不可）。
    ///
    /// `UnknownTask` 也判不可：把「没查过」当成「不缺」是完整性门禁最典型的
    /// 静默绕过。
    #[must_use]
    pub fn is_actionable(&self) -> bool {
        matches!(self, CompletenessVerdict::Complete)
    }

    /// 全部问句（出口一）。
    #[must_use]
    pub fn questions(&self) -> Vec<String> {
        match self {
            CompletenessVerdict::Complete => Vec::new(),
            CompletenessVerdict::Missing { missing, .. } => {
                missing.iter().map(|item| item.question.clone()).collect()
            }
            CompletenessVerdict::UnknownTask { task } => vec![format!(
                "任务 {task} 不在 JPA-01-013 §9.2 的必需上下文清单内，请确认要做什么"
            )],
        }
    }

    /// 全部限制说明（出口二）。
    #[must_use]
    pub fn limitations(&self) -> Vec<String> {
        match self {
            CompletenessVerdict::Complete => Vec::new(),
            CompletenessVerdict::Missing { missing, .. } => {
                missing.iter().map(|item| item.limitation.clone()).collect()
            }
            CompletenessVerdict::UnknownTask { task } => vec![format!(
                "未知任务 {task}：本层不为其构造上下文，因此不产出计划"
            )],
        }
    }
}

/// §9.2 上下文完整性检查。
#[must_use]
pub fn check_completeness(context: &AgentContext, task: &str) -> CompletenessVerdict {
    let Some(required) = jpa_domain::agent::required_context_for(task) else {
        return CompletenessVerdict::UnknownTask {
            task: task.to_string(),
        };
    };
    let mut missing = Vec::new();
    for (slot_label, key) in required {
        let Some(slot) = ContextSlot::from_label(slot_label) else {
            // 检查表里的标签必须能解析成六类投影之一；解析不出来是表写错，
            // 按缺失报名而不是跳过（跳过等于把该行变成「无要求」）。
            missing.push(MissingContext {
                slot: ContextSlot::Execution,
                key,
                question: format!("请补充 {slot_label} 上下文的 {key}"),
                limitation: format!("上下文标签 {slot_label} 不在 §9.1 六类之内，无法核对 {key}"),
            });
            continue;
        };
        if context.find(slot, key).is_none() {
            missing.push(MissingContext {
                slot,
                key,
                question: format!("请提供 {key}（{} 上下文）", slot.label()),
                limitation: format!("缺少 {key}，无法执行 {task}：本层不构造该数据"),
            });
        }
    }
    if missing.is_empty() {
        CompletenessVerdict::Complete
    } else {
        CompletenessVerdict::Missing {
            task: task.to_string(),
            missing,
        }
    }
}

/// 会话台账的操作错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LedgerError {
    /// 会话不存在
    NotFound(String),
    /// 转移不在 §22.2 的边集内
    IllegalTransition {
        /// 当前状态
        from: PlanStatus,
        /// 请求状态
        to: PlanStatus,
    },
    /// 会话已进入终态，不再接受写入
    Closed(String),
}

/// 运行期会话台账（按会话 ID 有序，遍历确定性）。
#[derive(Debug, Default, Clone)]
pub struct SessionLedger {
    sessions: std::collections::BTreeMap<String, AgentSession>,
}

impl SessionLedger {
    /// 空台账。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记会话（同 ID 覆盖是错误：会话 ID 唯一）。
    pub fn insert(&mut self, session: AgentSession) -> Result<(), LedgerError> {
        if self.sessions.contains_key(&session.id) {
            return Err(LedgerError::IllegalTransition {
                from: session.status,
                to: session.status,
            });
        }
        self.sessions.insert(session.id.clone(), session);
        Ok(())
    }

    /// 会话数量。
    #[must_use]
    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    /// 取会话。
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&AgentSession> {
        self.sessions.get(id)
    }

    /// 全部会话（ID 升序）。
    #[must_use]
    pub fn list(&self) -> Vec<&AgentSession> {
        self.sessions.values().collect()
    }

    /// 未进入终态的会话。
    #[must_use]
    pub fn active(&self) -> Vec<&AgentSession> {
        self.sessions
            .values()
            .filter(|s| !s.is_terminal())
            .collect()
    }

    /// 终态会话。
    #[must_use]
    pub fn closed(&self) -> Vec<&AgentSession> {
        self.sessions.values().filter(|s| s.is_terminal()).collect()
    }

    /// 追加一条上下文事实（§13.3「变更保留历史」⇒ 只追加，不改写）。
    pub fn record_fact(
        &mut self,
        id: &str,
        fact: ContextFact,
        at: Timestamp,
    ) -> Result<(), LedgerError> {
        let session = self.mutable(id)?;
        session.context.insert(fact);
        session.updated_at = at;
        Ok(())
    }

    /// 挂上一份计划：需要审批的计划**必须**停在 `APPROVAL_PENDING`（O9）。
    ///
    /// 调用前置条件是会话处于 [`PlanStatus::Planning`]——§22.2 里只有
    /// `PLANNING → APPROVAL_PENDING | READY` 两条出边，别的状态想挂计划就是一次
    /// 非法转移，直接拒绝。
    pub fn attach_plan(
        &mut self,
        id: &str,
        plan: TaskPlan,
        at: Timestamp,
    ) -> Result<PlanStatus, LedgerError> {
        let session = self.mutable(id)?;
        let next = if plan.requires_approval() {
            PlanStatus::ApprovalPending
        } else {
            PlanStatus::Ready
        };
        if !session.status.can_transition_to(next) {
            return Err(LedgerError::IllegalTransition {
                from: session.status,
                to: next,
            });
        }
        session.plan = Some(plan);
        session.status = next;
        session.updated_at = at;
        Ok(next)
    }

    /// 沿 §22.2 的边集推进状态。
    pub fn advance(&mut self, id: &str, to: PlanStatus, at: Timestamp) -> Result<(), LedgerError> {
        let session = self.mutable(id)?;
        if !session.status.can_transition_to(to) {
            return Err(LedgerError::IllegalTransition {
                from: session.status,
                to,
            });
        }
        session.status = to;
        session.updated_at = at;
        Ok(())
    }

    /// 平台侧授予自主等级（O9：只升不降，且返回实际生效值供审计）。
    pub fn grant(
        &mut self,
        id: &str,
        level: AutonomyLevel,
        at: Timestamp,
    ) -> Result<AutonomyLevel, LedgerError> {
        let session = self.mutable(id)?;
        session.grant_autonomy(level, at.clone());
        session.updated_at = at;
        Ok(session.granted_autonomy)
    }

    /// 继承事实中已过期的键清单（§9.3 末句）。
    #[must_use]
    pub fn stale_inherited(&self, id: &str, current: &TargetFingerprint) -> Vec<String> {
        let Some(session) = self.get(id) else {
            return Vec::new();
        };
        session
            .context
            .facts()
            .iter()
            .filter(|fact| !current.still_applies_to(fact))
            .map(|fact| format!("{}:{}", fact.slot.label(), fact.key))
            .collect()
    }

    /// 取可写会话：不存在报 `NotFound`，终态报 `Closed`。
    fn mutable(&mut self, id: &str) -> Result<&mut AgentSession, LedgerError> {
        let session = self
            .sessions
            .get_mut(id)
            .ok_or_else(|| LedgerError::NotFound(id.to_string()))?;
        if session.is_terminal() {
            return Err(LedgerError::Closed(id.to_string()));
        }
        Ok(session)
    }
}

/// 平台强制预算上限 → domain 预算（O10：预算的权威出处是策略引擎，不是 Agent）。
///
/// `max_duration_secs` 缺位时**不设限**（`u64::MAX`）而不是取一个默认小值：
/// 静默收紧会让合法请求在无人知情的情况下被拒（§24.10 第 6 条同一口径）。
#[must_use]
pub fn platform_budget(
    duration: &jpa_security::policy::DurationLimits,
    resources: &jpa_security::policy::ResourceLimits,
) -> jpa_domain::agent::ResourceBudget {
    jpa_domain::agent::ResourceBudget {
        timeout_seconds: duration.max_duration_secs.unwrap_or(u64::MAX),
        max_memory_bytes: resources.max_memory_mb.map(|mb| mb * 1_048_576),
        max_output_bytes: resources.max_output_bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::agent::{AutonomyLevel, ContextTrust, ResourceBudget, REQUIRED_CONTEXT};

    fn fact(slot: ContextSlot, key: &str, value: &str, trust: ContextTrust) -> ContextFact {
        ContextFact {
            slot,
            key: key.to_string(),
            value: value.to_string(),
            trust,
            origin: None,
        }
    }

    fn context_with(pairs: &[(&str, &str)]) -> AgentContext {
        let mut ctx = AgentContext::new();
        for (slot_label, key) in pairs {
            let slot = ContextSlot::from_label(slot_label).expect("§9.1 六类投影标签");
            ctx.insert(fact(slot, key, "v", ContextTrust::PlatformQueried));
        }
        ctx
    }

    fn session(id: &str, status: PlanStatus) -> AgentSession {
        AgentSession {
            status,
            ..AgentSession::new(
                id,
                "定位响应时间上升",
                Timestamp::from_unix_millis(1_700_000_000_000),
            )
        }
    }

    /// §9.2 的六行检查表逐行可用，且缺失时两条出口都在、没有第三条「补一个」。
    #[test]
    fn completeness_never_fabricates_a_substitute() {
        let ctx = AgentContext::new();
        for (task, required) in REQUIRED_CONTEXT {
            let verdict = check_completeness(&ctx, task);
            let CompletenessVerdict::Missing { missing, .. } = &verdict else {
                panic!("空上下文对 {task} 应当报缺失，实际 {verdict:?}");
            };
            assert_eq!(missing.len(), required.len(), "{task} 的缺失清单不完整");
            assert!(!verdict.is_actionable());
            assert_eq!(verdict.questions().len(), required.len());
            assert_eq!(verdict.limitations().len(), required.len());
            // 每条缺失都必须同时给出问句与限制说明（两条出口缺一不可）。
            for item in missing {
                assert!(item.question.contains(item.key));
                assert!(item.limitation.contains(item.key));
            }
            // 补全后必须通过——反向证明检查表真的在读上下文。
            let full = context_with(required);
            assert_eq!(
                check_completeness(&full, task),
                CompletenessVerdict::Complete
            );
        }
    }

    /// 未知任务名判 `UnknownTask`，不得当成「无必需项所以可执行」。
    #[test]
    fn unknown_task_is_not_treated_as_complete() {
        let verdict = check_completeness(&AgentContext::new(), "guess-my-intent");
        assert_eq!(
            verdict,
            CompletenessVerdict::UnknownTask {
                task: "guess-my-intent".to_string()
            }
        );
        assert!(!verdict.is_actionable());
        assert_eq!(verdict.questions().len(), 1);
        assert_eq!(verdict.limitations().len(), 1);
    }

    /// 部分缺失只报缺的那几项，顺序与检查表一致。
    #[test]
    fn partial_context_reports_only_the_missing_keys_in_table_order() {
        let ctx = context_with(&[("target", "jvm_instance")]);
        let verdict = check_completeness(&ctx, "cpu-profile");
        let CompletenessVerdict::Missing { missing, .. } = &verdict else {
            panic!("cpu-profile 缺 time_window/collect_permission，实际 {verdict:?}");
        };
        let keys: Vec<&str> = missing.iter().map(|item| item.key).collect();
        assert_eq!(keys, vec!["time_window", "collect_permission"]);
        assert_eq!(missing[0].slot, ContextSlot::Analysis);
        assert_eq!(missing[1].slot, ContextSlot::User);
    }

    /// 继承事实的三问复核：换目标即过期，未记录维度不误判。
    #[test]
    fn inherited_facts_go_stale_when_the_target_moves() {
        let inherited = fact(
            ContextSlot::Target,
            "jvm_instance",
            "jvm-42",
            ContextTrust::Inherited,
        );
        let same = TargetFingerprint {
            jvm_instance_id: Some("jvm-42".to_string()),
            window: None,
            data_version: None,
        };
        let moved = TargetFingerprint {
            jvm_instance_id: Some("jvm-99".to_string()),
            window: None,
            data_version: None,
        };
        assert!(same.still_applies_to(&inherited));
        assert!(!moved.still_applies_to(&inherited));
        // 非继承档位不参与复核（用户当场给的信息不存在「仍然适用」问题）。
        let fresh = fact(
            ContextSlot::Target,
            "jvm_instance",
            "jvm-42",
            ContextTrust::UserProvided,
        );
        assert!(moved.still_applies_to(&fresh));
        // 当前侧没有该维度 ⇒ 无从复核 ⇒ 不判过期。
        let blind = TargetFingerprint::default();
        assert!(blind.still_applies_to(&inherited));
        // 时间窗口维度走 analysis 投影。
        let window = fact(
            ContextSlot::Analysis,
            "time_window",
            "1000..2000",
            ContextTrust::Inherited,
        );
        let shifted = TargetFingerprint {
            jvm_instance_id: None,
            window: Some((5_000, 9_000)),
            data_version: None,
        };
        assert!(!shifted.still_applies_to(&window));
    }

    /// 高风险计划必须停在待审批态；无审批需求的计划直接 READY（O9）。
    #[test]
    fn attaching_a_high_risk_plan_parks_it_for_approval() {
        let at = Timestamp::from_unix_millis(1_700_000_000_000);
        let plain = TaskPlan {
            id: "plan-plain".to_string(),
            objective: "查询".to_string(),
            scope: "本会话".to_string(),
            context: AgentContext::new(),
            steps: vec![jpa_domain::agent::PlanStep {
                id: "s1".to_string(),
                objective: "读指标".to_string(),
                capability_id: Some("monitor.jvm".to_string()),
                depends_on: vec![],
                requires_online_collection: false,
                autonomy_required: AutonomyLevel::A1,
                risk_level: "L0".to_string(),
                needs_approval: false,
            }],
            required_capabilities: vec!["monitor.jvm".to_string()],
            required_data: vec![],
            permission_requirements: vec![],
            resource_budget: ResourceBudget::default(),
            risk_level: "L0".to_string(),
            acceptance_criteria: vec!["给出数值".to_string()],
            status: PlanStatus::Planning,
            revision: 0,
            supersedes: None,
            change_reason: None,
        };
        let mut ledger = SessionLedger::new();
        ledger.insert(session("s-1", PlanStatus::Planning)).unwrap();
        ledger.insert(session("s-2", PlanStatus::Planning)).unwrap();
        assert_eq!(
            ledger
                .attach_plan("s-1", plain.clone(), at.clone())
                .unwrap(),
            PlanStatus::Ready
        );
        let risky = TaskPlan {
            steps: vec![jpa_domain::agent::PlanStep {
                needs_approval: true,
                ..plain.steps[0].clone()
            }],
            ..plain.clone()
        };
        assert_eq!(
            ledger.attach_plan("s-2", risky, at.clone()).unwrap(),
            PlanStatus::ApprovalPending,
            "需要审批的计划不得落在 READY（审批永不自执行）"
        );
        assert!(ledger.get("s-1").unwrap().plan.is_some());
    }

    /// 推进只认 §22.2 的边；非法转移不改状态。
    #[test]
    fn advance_follows_the_s22_2_edges_only() {
        let at = Timestamp::from_unix_millis(1_700_000_000_000);
        let mut ledger = SessionLedger::new();
        ledger.insert(session("s-1", PlanStatus::Planning)).unwrap();
        assert_eq!(
            ledger.advance("s-1", PlanStatus::Running, at.clone()),
            Err(LedgerError::IllegalTransition {
                from: PlanStatus::Planning,
                to: PlanStatus::Running
            })
        );
        assert_eq!(ledger.get("s-1").unwrap().status, PlanStatus::Planning);
        ledger
            .advance("s-1", PlanStatus::Ready, at.clone())
            .unwrap();
        ledger
            .advance("s-1", PlanStatus::Running, at.clone())
            .unwrap();
        assert_eq!(
            ledger.advance("s-1", PlanStatus::ApprovalPending, at.clone()),
            Err(LedgerError::IllegalTransition {
                from: PlanStatus::Running,
                to: PlanStatus::ApprovalPending
            }),
            "执行中回头补审批就是绕过原有审批边界"
        );
    }

    /// 终态会话只读：任何写入报 `Closed`，历史不丢。
    #[test]
    fn closed_sessions_reject_writes_and_keep_history() {
        let at = Timestamp::from_unix_millis(1_700_000_000_000);
        let mut ledger = SessionLedger::new();
        ledger
            .insert(session("s-done", PlanStatus::Running))
            .unwrap();
        ledger
            .advance("s-done", PlanStatus::Completed, at.clone())
            .unwrap();
        assert_eq!(
            ledger.record_fact(
                "s-done",
                fact(
                    ContextSlot::Target,
                    "jvm_instance",
                    "jvm-1",
                    ContextTrust::PlatformQueried
                ),
                at.clone()
            ),
            Err(LedgerError::Closed("s-done".to_string()))
        );
        assert!(ledger.get("s-done").unwrap().context.is_empty());
        assert_eq!(ledger.closed().len(), 1);
        assert!(ledger.active().is_empty());
        assert_eq!(
            ledger.record_fact(
                "ghost",
                fact(ContextSlot::User, "k", "v", ContextTrust::UserProvided),
                at.clone()
            ),
            Err(LedgerError::NotFound("ghost".to_string()))
        );
    }

    /// 台账只追加：同键两条事实都在，读取取最后一条，遍历顺序确定。
    #[test]
    fn ledger_appends_facts_and_lists_deterministically() {
        let at = Timestamp::from_unix_millis(1_700_000_000_000);
        let mut ledger = SessionLedger::new();
        for id in ["s-b", "s-a"] {
            ledger.insert(session(id, PlanStatus::Created)).unwrap();
        }
        ledger
            .record_fact(
                "s-a",
                fact(
                    ContextSlot::Target,
                    "jvm_instance",
                    "jvm-1",
                    ContextTrust::Inherited,
                ),
                at.clone(),
            )
            .unwrap();
        ledger
            .record_fact(
                "s-a",
                fact(
                    ContextSlot::Target,
                    "jvm_instance",
                    "jvm-2",
                    ContextTrust::PlatformQueried,
                ),
                at.clone(),
            )
            .unwrap();
        let session = ledger.get("s-a").unwrap();
        assert_eq!(session.context.facts().len(), 2, "变更必须保留历史");
        assert_eq!(
            session
                .context
                .find(ContextSlot::Target, "jvm_instance")
                .unwrap()
                .value,
            "jvm-2"
        );
        let ids: Vec<&str> = ledger.list().iter().map(|item| item.id.as_str()).collect();
        assert_eq!(ids, vec!["s-a", "s-b"], "遍历顺序必须是 ID 升序");
        let stale = ledger.stale_inherited(
            "s-a",
            &TargetFingerprint {
                // 当前目标是 jvm-2：继承自上一会话的 jvm-1 推断必须复核掉，
                // 而本会话平台查得的那条不参与复核（不是继承档位）。
                jvm_instance_id: Some("jvm-2".to_string()),
                window: None,
                data_version: None,
            },
        );
        assert_eq!(stale, vec!["target:jvm_instance"], "只有继承那条参与复核");
    }

    /// 授予只升不降（O9），且非法会话名不误改状态。
    #[test]
    fn grant_is_monotone_and_never_creates_a_session() {
        let at = Timestamp::from_unix_millis(1_700_000_000_000);
        let mut ledger = SessionLedger::new();
        ledger.insert(session("s-1", PlanStatus::Created)).unwrap();
        assert_eq!(
            ledger.grant("s-1", AutonomyLevel::A3, at.clone()).unwrap(),
            AutonomyLevel::A3
        );
        assert_eq!(
            ledger.grant("s-1", AutonomyLevel::A1, at.clone()).unwrap(),
            AutonomyLevel::A3,
            "降级授予被忽略：撤回权限走新会话"
        );
        assert_eq!(
            ledger.grant("ghost", AutonomyLevel::A4, at.clone()),
            Err(LedgerError::NotFound("ghost".to_string()))
        );
        assert_eq!(ledger.len(), 1);
    }

    /// 平台预算映射：策略缺位是不设限，而不是默认小值。
    #[test]
    fn platform_budget_comes_from_the_policy_engine() {
        let budget = platform_budget(
            &jpa_security::policy::DurationLimits {
                max_duration_secs: Some(600),
                max_sampling_window_secs: Some(60),
            },
            &jpa_security::policy::ResourceLimits {
                max_cpu_percent: Some(40),
                max_memory_mb: Some(512),
                max_output_bytes: Some(1_048_576),
            },
        );
        assert_eq!(
            budget,
            ResourceBudget {
                timeout_seconds: 600,
                max_memory_bytes: Some(512 * 1_048_576),
                max_output_bytes: Some(1_048_576),
            }
        );
        let open = platform_budget(
            &jpa_security::policy::DurationLimits::default(),
            &jpa_security::policy::ResourceLimits::default(),
        );
        assert_eq!(open.timeout_seconds, u64::MAX, "策略缺位 ⇒ 不设限");
        assert_eq!(open.max_memory_bytes, None);
        assert!(ResourceBudget {
            timeout_seconds: 120,
            ..Default::default()
        }
        .within(&open));
    }
}
