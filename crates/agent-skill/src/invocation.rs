//! 调用生命周期（JPA-06-003 §5.1 执行组件、§5.2 执行流程、§10 工作记忆、§6.4 结果状态）。
//!
//! # 六个步骤，一条不可拆的链
//!
//! 步骤名直接取 [`jpa_domain::agent::SkillExecution::STAGES`]（§10 原文顺序），
//! 不在本层另立一套阶段标签——入库的 `skill_execution.stage` 与内存里的追踪
//! 必须是同一批字符串，否则「审计说走到了 execute、库里写着 execute」这种
//! 巧合式一致会成为测试的假阳性。
//!
//! ```text
//! validate → route → permission → execute → normalize → audit
//! ```
//!
//! # 为什么权限与执行是注入的 trait
//!
//! 依赖方向是 `agent-core → agent-skill`（C4/**D-308**），反过来会成环。更实质的
//! 理由是 **O10**：可信授权对象只能由平台侧构造，Skill 框架若自带一份权限判定，
//! 就等于给了 Skill 面一个可以绕开 `agent-core::guard::SecurityGate` 的旁路。
//! 因此本模块只定义 [`PermissionGate`]／[`CapabilityRouter`]／[`SkillExecutor`]／
//! [`AuditRecorder`] 四个口子，真实实现由 `agent-core` 在 Stage 6 装配：
//! 判定住在闸门，Skill 面只负责按顺序问、并按答案走或停。
//!
//! # 审计不可跳过
//!
//! 任一步失败都会走到 audit 段并落一条 [`InvocationTrace`]；审计写入失败时按
//! §16.4 fail-closed 把结果翻成失败（[`StageFailure::Audit`]），因为「没记上」
//! 与「记了失败」在合规上是两件事。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use jpa_contracts::tool::{ResultStatus, ToolErrorCode};
use jpa_domain::agent::SkillExecution;

use crate::manifest::SkillManifest;
use crate::validator::{SkillValidator, ValidationFailure};

/// 生命周期六个步骤（复用 domain 的单点定义）。
pub const STAGES: [&str; 6] = SkillExecution::STAGES;

/// 步骤序号常量（`STAGES` 的下标）。
pub mod stage {
    /// 参数与元数据校验。
    pub const VALIDATE: usize = 0;
    /// 能力路由。
    pub const ROUTE: usize = 1;
    /// 权限判定。
    pub const PERMISSION: usize = 2;
    /// 执行。
    pub const EXECUTE: usize = 3;
    /// 结果规范化。
    pub const NORMALIZE: usize = 4;
    /// 审计记录。
    pub const AUDIT: usize = 5;
}

/// 一次 Skill 调用请求（调用方提交的业务参数）。
///
/// 这里刻意**不**放任何授权字段：§12.4 与 O10 要求「外部 Agent 只能提交必要的
/// 业务上下文，不能直接构造可信授权对象」。授权由 [`PermissionGate`] 在可信侧解析。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRequest {
    /// 幂等键（§5.5：同一请求重放不得造出两条执行记录）。
    pub request_id: String,
    /// 目标 Skill ID。
    pub skill_id: String,
    /// 指定版本；`None` = 用注册表发现的最新版本。
    pub skill_version: Option<String>,
    /// 归属会话（可缺：CLI 直调不经会话，§10.1）。
    pub session_id: Option<String>,
    /// 调用入口（`cli` / `desktop` / `skill`），只为审计标注，不参与判定。
    pub entry: String,
    /// 参数表（键必须来自 manifest `inputs`）。
    pub arguments: BTreeMap<String, String>,
}

impl SkillRequest {
    /// 最小请求。
    #[must_use]
    pub fn new(request_id: impl Into<String>, skill_id: impl Into<String>) -> Self {
        Self {
            request_id: request_id.into(),
            skill_id: skill_id.into(),
            skill_version: None,
            session_id: None,
            entry: String::new(),
            arguments: BTreeMap::new(),
        }
    }
}

/// 路由结果：一个可调用目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteTarget {
    /// Capability ID。
    pub capability_id: String,
    /// 实际选定的能力版本。
    pub version: String,
    /// 是否需要审批或在线采集之外的额外门槛（供 permission 段透传给闸门）。
    pub requires_approval: bool,
}

/// 权限判定输入（Skill 面的最小画像，非可信授权对象）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvocationContext {
    /// 审计主体。
    pub principal: String,
    /// 调用入口。
    pub entry: String,
    /// Agent 身份（`None` = 人在场）。
    pub agent_id: Option<String>,
    /// 会话。
    pub session_id: Option<String>,
    /// 幂等键。
    pub request_id: String,
}

/// 拒绝理由（跨步骤的统一形态）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    /// 契约错误码。
    pub code: ToolErrorCode,
    /// 披露文案。
    pub reason: String,
}

/// 执行原始结果。
#[derive(Debug, Clone, PartialEq)]
pub struct RawOutcome {
    /// 状态标签（必须是 §6.4 八态之一，由 normalize 段核验）。
    pub status: String,
    /// 输出（键来自 manifest `outputs`）。
    pub outputs: BTreeMap<String, serde_json::Value>,
    /// 转异步后的任务标识（§5.3「同步预算内应返回任务标识」）。
    pub task_id: Option<String>,
    /// 执行侧披露（限制、缺口、脱敏说明）。
    pub disclosure: Vec<String>,
}

impl RawOutcome {
    /// 构造一个带状态标签的结果。
    #[must_use]
    pub fn with_status(status: impl Into<String>) -> Self {
        Self {
            status: status.into(),
            outputs: BTreeMap::new(),
            task_id: None,
            disclosure: Vec::new(),
        }
    }
}

/// 能力路由口子（真实实现：`agent-core::tools::Router` + `CapabilityRegistry`）。
pub trait CapabilityRouter: Send + Sync {
    /// 解析一个 Capability ID 为可调用目标；不可路由返回 `None`。
    fn route(&self, capability_id: &str) -> Option<RouteTarget>;
}

/// 权限判定口子（真实实现：`agent-core::guard::SecurityGate`）。
pub trait PermissionGate: Send + Sync {
    /// 判定本次调用能否继续；被拒时给出契约码与披露文案。
    fn check(
        &self,
        context: &InvocationContext,
        skill: &SkillManifest,
        targets: &[RouteTarget],
    ) -> Result<(), Rejection>;
}

/// 执行口子（真实实现：`agent-core` 打到 `application` service 真出口）。
pub trait SkillExecutor: Send + Sync {
    /// 执行已路由的能力集合。
    fn execute(
        &self,
        context: &InvocationContext,
        skill: &SkillManifest,
        targets: &[RouteTarget],
        arguments: &BTreeMap<String, String>,
    ) -> Result<RawOutcome, Rejection>;
}

/// 审计口子（真实实现：`jpa-audit` 事件流；C3 裁定不建 `skill_audit_event` 表）。
pub trait AuditRecorder: Send + Sync {
    /// 记录一条生命周期轨迹；写失败要如实返回错误。
    fn record(&self, trace: &InvocationTrace) -> Result<(), String>;
}

/// 一次调用的生命周期轨迹（走到哪一步、结果如何）。
#[derive(Debug, Clone, PartialEq)]
pub struct InvocationTrace {
    /// 幂等键。
    pub request_id: String,
    /// Skill ID。
    pub skill_id: String,
    /// Skill 版本。
    pub skill_version: String,
    /// 会话。
    pub session_id: Option<String>,
    /// 最深到达步骤（[`STAGES`] 下标对应值）。
    pub stage: &'static str,
    /// 结果状态标签。
    pub status: String,
    /// 失败/拒绝时的错误码。
    pub error_code: Option<String>,
    /// 披露集合（含限制说明）。
    pub disclosure: Vec<String>,
}

impl InvocationTrace {
    /// 步骤下标对应的标签。
    #[must_use]
    pub fn stage_at(index: usize) -> &'static str {
        STAGES[index.min(STAGES.len() - 1)]
    }
}

/// 规范化后的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedOutcome {
    /// §6.4 八态之一。
    pub status: ResultStatus,
    /// 输出。
    pub outputs: BTreeMap<String, serde_json::Value>,
    /// 异步任务标识（同步预算内未完成时给出）。
    pub task_id: Option<String>,
    /// 披露集合。
    pub disclosure: Vec<String>,
}

/// 失败发生在哪一步。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageFailure {
    /// validate：manifest 校验未过。
    Validate(ValidationFailure),
    /// validate：参数问题（必填缺失 / 未声明参数 / 空请求键）。
    BadParameter {
        /// 披露文案
        detail: String,
    },
    /// route：能力不可路由。
    Unroutable {
        /// Capability ID
        capability_id: String,
    },
    /// route：Skill 没声明任何能力（不该发生，装载期已拦）。
    NoCapabilities,
    /// permission / execute：闸门或执行侧给出的拒绝。
    Rejected {
        /// 契约码
        code: ToolErrorCode,
        /// 披露文案
        reason: String,
    },
    /// normalize：状态标签不在 §6.4 八态内。
    UnknownStatus {
        /// 实际标签
        label: String,
    },
    /// normalize：`request_response` 模式下转异步却没有披露说明（§5.3 要求
    /// 「返回任务标识，并允许查询任务状态」，说明缺失等于调用方不知道该轮询）。
    DeferredWithoutDisclosure {
        /// 任务标识
        task_id: String,
    },
    /// audit：审计写入失败（fail-closed 翻成失败）。
    Audit {
        /// 底层错误
        detail: String,
    },
}

impl StageFailure {
    /// 披露文案。
    #[must_use]
    pub fn disclose(&self) -> String {
        match self {
            StageFailure::Validate(failure) => failure.disclose(),
            StageFailure::BadParameter { detail } => detail.clone(),
            StageFailure::Unroutable { capability_id } => {
                format!("Capability \"{capability_id}\" 当前不可路由")
            }
            StageFailure::NoCapabilities => "Skill 未声明任何 Capability".to_string(),
            StageFailure::Rejected { reason, .. } => reason.clone(),
            StageFailure::UnknownStatus { label } => format!(
                "执行结果状态 \"{label}\" 不在 §6.4 八态（{}）内",
                ResultStatus::ALL
                    .into_iter()
                    .map(ResultStatus::label)
                    .collect::<Vec<_>>()
                    .join("/")
            ),
            StageFailure::DeferredWithoutDisclosure { task_id } => {
                format!("同步预算内未完成，已转异步任务 {task_id}，但执行侧没有披露说明")
            }
            StageFailure::Audit { detail } => {
                format!("审计记录写入失败，按 fail-closed 拒绝本次调用：{detail}")
            }
        }
    }

    /// 契约错误码。
    #[must_use]
    pub fn code(&self) -> ToolErrorCode {
        match self {
            StageFailure::Validate(failure) => failure.code(),
            StageFailure::BadParameter { .. } => ToolErrorCode::InvalidInput,
            StageFailure::Unroutable { .. } | StageFailure::NoCapabilities => {
                ToolErrorCode::CapabilityNotFound
            }
            StageFailure::Rejected { code, .. } => *code,
            StageFailure::UnknownStatus { .. } | StageFailure::DeferredWithoutDisclosure { .. } => {
                ToolErrorCode::DataInvalid
            }
            StageFailure::Audit { .. } => ToolErrorCode::InternalError,
        }
    }
}

/// 一次调用的最终产物：轨迹 + 可选结果。
#[derive(Debug, Clone, PartialEq)]
pub struct InvocationOutcome {
    /// 生命周期轨迹（永远有，包括失败）。
    pub trace: InvocationTrace,
    /// 规范化结果；被拒或审计失败时为 `None`。
    pub result: Option<NormalizedOutcome>,
    /// 失败步骤（成功为 `None`）。
    pub failure: Option<StageFailure>,
}

impl InvocationOutcome {
    /// 是否成功走完六步。
    #[must_use]
    pub fn is_success(&self) -> bool {
        self.failure.is_none()
    }
}

/// 生命周期装配器。
pub struct InvocationPipeline {
    validator: Arc<SkillValidator>,
    router: Arc<dyn CapabilityRouter>,
    gate: Arc<dyn PermissionGate>,
    executor: Arc<dyn SkillExecutor>,
    auditor: Arc<dyn AuditRecorder>,
    /// 已知 Skill 集合（`(id, version)` → manifest）；`route` 段前先解析版本。
    catalog: Arc<dyn SkillCatalog>,
}

/// Skill 解析口子（真实实现：[`crate::registry::SkillRegistry`] 的包装）。
pub trait SkillCatalog: Send + Sync {
    /// 解析请求目标 Skill；`version = None` 时给最新版本。
    fn resolve(&self, skill_id: &str, version: Option<&str>) -> Option<SkillManifest>;
}

impl std::fmt::Debug for InvocationPipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InvocationPipeline")
            .field("stages", &STAGES)
            .finish_non_exhaustive()
    }
}

impl InvocationPipeline {
    /// 装配生命周期。
    #[must_use]
    pub fn new(
        validator: Arc<SkillValidator>,
        catalog: Arc<dyn SkillCatalog>,
        router: Arc<dyn CapabilityRouter>,
        gate: Arc<dyn PermissionGate>,
        executor: Arc<dyn SkillExecutor>,
        auditor: Arc<dyn AuditRecorder>,
    ) -> Self {
        Self {
            validator,
            catalog,
            router,
            gate,
            executor,
            auditor,
        }
    }

    /// 走完六个步骤。
    ///
    /// 失败即停止后续步骤（被拦在执行之前就不该执行），但**审计段总会走**：
    /// 拦了多少次是 §9.1「操作可审计」要看的数据。
    pub fn run(&self, context: &InvocationContext, request: &SkillRequest) -> InvocationOutcome {
        let mut failure: Option<StageFailure> = None;
        let mut result: Option<NormalizedOutcome> = None;
        let mut reached = stage::VALIDATE;

        // 0) 版本解析：找不到 Skill 属于 validate 段之前的事实，但状态与披露
        //    仍按同一条链给出（否则 CLI 会拿到一个没有轨迹的裸错误）。
        let skill = match self
            .catalog
            .resolve(&request.skill_id, request.skill_version.as_deref())
        {
            Some(skill) => skill,
            None => {
                failure = Some(StageFailure::Rejected {
                    code: ToolErrorCode::SkillNotFound,
                    reason: format!(
                        "Skill \"{}\"（版本 {:?}）不在注册表内",
                        request.skill_id, request.skill_version
                    ),
                });
                result = None;
                return self.finish(context, request, None, reached, failure, result);
            }
        };

        // 1) validate：manifest 语义校验 + 参数面校验。
        if failure.is_none() {
            if let Some(violation) = self.validator.validate(&skill).into_iter().next() {
                failure = Some(StageFailure::Validate(violation));
            }
        }
        if failure.is_none() {
            failure = match validate_arguments(&skill, request) {
                Ok(()) => None,
                Err(detail) => Some(StageFailure::BadParameter { detail }),
            };
        }

        // 2) route：每个声明的 Capability 都要能落到可调用目标。
        let mut targets: Vec<RouteTarget> = Vec::new();
        if failure.is_none() {
            reached = stage::ROUTE;
            if skill.skill.capabilities.is_empty() {
                failure = Some(StageFailure::NoCapabilities);
            } else {
                for capability_id in &skill.skill.capabilities {
                    match self.router.route(capability_id) {
                        Some(target) => targets.push(target),
                        None => {
                            failure = Some(StageFailure::Unroutable {
                                capability_id: capability_id.clone(),
                            });
                            break;
                        }
                    }
                }
            }
        }

        // 3) permission：判定完全交给可信闸门，本层不复算权限。
        if failure.is_none() {
            reached = stage::PERMISSION;
            if let Err(rejection) = self.gate.check(context, &skill, &targets) {
                failure = Some(StageFailure::Rejected {
                    code: rejection.code,
                    reason: rejection.reason,
                });
            }
        }

        // 4) execute
        let mut raw: Option<RawOutcome> = None;
        if failure.is_none() {
            reached = stage::EXECUTE;
            match self
                .executor
                .execute(context, &skill, &targets, &request.arguments)
            {
                Ok(outcome) => raw = Some(outcome),
                Err(rejection) => {
                    failure = Some(StageFailure::Rejected {
                        code: rejection.code,
                        reason: rejection.reason,
                    })
                }
            }
        }

        // 5) normalize：状态必须是 §6.4 八态之一；转异步必须带披露。
        if failure.is_none() {
            reached = stage::NORMALIZE;
            match raw {
                Some(outcome) => match normalize(&skill, outcome) {
                    Ok(normalized) => result = Some(normalized),
                    Err(step) => failure = Some(step),
                },
                None => {
                    failure = Some(StageFailure::Rejected {
                        code: ToolErrorCode::InternalError,
                        reason: "执行段没有产出结果，也没有给出拒绝理由".to_string(),
                    })
                }
            }
        }

        self.finish(context, request, Some(&skill), reached, failure, result)
    }

    /// 组装轨迹并写审计（第六步）。
    fn finish(
        &self,
        context: &InvocationContext,
        request: &SkillRequest,
        skill: Option<&SkillManifest>,
        reached: usize,
        mut failure: Option<StageFailure>,
        mut result: Option<NormalizedOutcome>,
    ) -> InvocationOutcome {
        // 失败在哪一步，stage 就记那一步；成功记 audit（最深步）。
        let stage_label = if failure.is_some() {
            InvocationTrace::stage_at(reached)
        } else {
            InvocationTrace::stage_at(stage::AUDIT)
        };
        let status = result
            .as_ref()
            .map(|normalized| normalized.status.label().to_string())
            .unwrap_or_else(|| ResultStatus::Rejected.label().to_string());
        let mut disclosure: Vec<String> = result
            .as_ref()
            .map(|normalized| normalized.disclosure.clone())
            .unwrap_or_default();
        if let Some(step) = &failure {
            disclosure.insert(0, step.disclose());
        }
        let mut trace = InvocationTrace {
            request_id: request.request_id.clone(),
            skill_id: request.skill_id.clone(),
            skill_version: skill
                .map(|manifest| manifest.version().to_string())
                .or_else(|| request.skill_version.clone())
                .unwrap_or_default(),
            session_id: context.session_id.clone(),
            stage: stage_label,
            status,
            error_code: failure.as_ref().map(|step| format!("{:?}", step.code())),
            disclosure,
        };

        // 6) audit：无论成败都要记。写失败按 fail-closed 把成功翻成失败。
        match self.auditor.record(&trace) {
            Ok(()) => {}
            Err(detail) => {
                let audit_failure = StageFailure::Audit { detail };
                // 已经有更早的失败时保留更早那条（原因比「审计也写挂了」更重要），
                // 但把审计失败追加进披露，两个事实都不丢。
                match &mut failure {
                    None => {
                        result = None;
                        trace.stage = InvocationTrace::stage_at(stage::AUDIT);
                        trace.status = ResultStatus::Rejected.label().to_string();
                        trace.disclosure.insert(0, audit_failure.disclose());
                        trace.error_code = Some(format!("{:?}", audit_failure.code()));
                        failure = Some(audit_failure);
                    }
                    Some(existing) => {
                        let note = audit_failure.disclose();
                        if !existing.disclose().contains(&note) {
                            trace.disclosure.push(note);
                        }
                    }
                }
            }
        }

        InvocationOutcome {
            trace,
            result,
            failure,
        }
    }
}

/// 参数面校验（§6.2 输入模型 + §4.2 `inputs` 声明）。
fn validate_arguments(skill: &SkillManifest, request: &SkillRequest) -> Result<(), String> {
    if request.request_id.trim().is_empty() {
        return Err("请求缺少 request_id，无法做幂等判定（§5.5）".to_string());
    }
    let declared: BTreeSet<&str> = skill
        .skill
        .inputs
        .iter()
        .map(|input| input.name.as_str())
        .collect();
    for input in &skill.skill.inputs {
        if input.required && !request.arguments.contains_key(&input.name) {
            return Err(format!(
                "缺少必填参数 {}（类型 {}）",
                input.name, input.kind
            ));
        }
    }
    for key in request.arguments.keys() {
        if !declared.contains(key.as_str()) {
            return Err(format!(
                "参数 {key} 未在 manifest.inputs 中声明：未声明参数不接受，避免 Skill 面出现隐式开关"
            ));
        }
    }
    Ok(())
}

/// 结果规范化（§6.4 八态 + §5.3 同步预算）。
fn normalize(
    skill: &SkillManifest,
    outcome: RawOutcome,
) -> Result<NormalizedOutcome, StageFailure> {
    let status =
        ResultStatus::from_label(&outcome.status).ok_or_else(|| StageFailure::UnknownStatus {
            label: outcome.status.clone(),
        })?;
    // 输出键必须来自 manifest 声明：多出来的键等于 Skill 在返回没承诺过的数据。
    let declared: BTreeSet<&str> = skill
        .skill
        .outputs
        .iter()
        .map(|output| output.name.as_str())
        .collect();
    for key in outcome.outputs.keys() {
        if !declared.contains(key.as_str()) {
            return Err(StageFailure::BadParameter {
                detail: format!("输出 {key} 未在 manifest.outputs 中声明"),
            });
        }
    }
    // 携带结果的状态必须有输出，否则「已完成但什么都没有」会在报告侧变成空章节。
    if status.carries_result() && outcome.outputs.is_empty() && outcome.task_id.is_none() {
        return Err(StageFailure::Rejected {
            code: ToolErrorCode::DataInvalid,
            reason: format!(
                "状态 {} 应当携带结果，但执行侧没有给出任何输出",
                status.label()
            ),
        });
    }
    let mut disclosure = outcome.disclosure.clone();
    // 先判「转异步必须带执行侧披露」：这条判据看的是执行侧给了什么，必须在平台
    // 补写缺口说明之前判，否则缺口说明会掩盖执行侧的沉默。
    if let Some(task_id) = &outcome.task_id {
        if disclosure.is_empty() {
            return Err(StageFailure::DeferredWithoutDisclosure {
                task_id: task_id.clone(),
            });
        }
    }
    if let Some(side) = status.gap_side() {
        disclosure.push(format!(
            "缺口在{}侧：{}",
            match side {
                jpa_contracts::tool::GapSide::Execution => "执行",
                jpa_contracts::tool::GapSide::Evidence => "证据",
            },
            status.meaning()
        ));
    }
    Ok(NormalizedOutcome {
        status,
        outputs: outcome.outputs,
        task_id: outcome.task_id,
        disclosure,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validator::ReferenceIndex;

    fn manifest() -> SkillManifest {
        SkillManifest::from_yaml(
            r#"skill:
  id: jpa.gc-analysis
  name: GC Analysis
  version: 1.0.0
  description: Analyze GC events.
  category: diagnosis
  compatibility:
    product:
      min_version: 2.0.0
  capabilities:
    - analysis.gc
  permissions:
    - dataset.read
  risk_level: L1
  inputs:
    - name: dataset_id
      type: string
      required: true
  outputs:
    - name: gc_analysis
      type: gc_analysis
  execution:
    mode: request_response
    timeout_seconds: 120
  resources:
    max_memory_mb: 1024
    max_cpu_percent: 50
  audit:
    enabled: true
"#,
        )
        .unwrap()
    }

    fn context() -> InvocationContext {
        InvocationContext {
            principal: "tester".to_string(),
            entry: "test".to_string(),
            agent_id: Some("agent-1".to_string()),
            session_id: Some("session-1".to_string()),
            request_id: "req-1".to_string(),
        }
    }

    fn request() -> SkillRequest {
        let mut request = SkillRequest::new("req-1", "jpa.gc-analysis");
        request.entry = "test".to_string();
        request
            .arguments
            .insert("dataset_id".to_string(), "ds-1".to_string());
        request
    }

    struct FixedCatalog;
    impl SkillCatalog for FixedCatalog {
        fn resolve(&self, skill_id: &str, version: Option<&str>) -> Option<SkillManifest> {
            let manifest = manifest();
            if manifest.skill.id != skill_id {
                return None;
            }
            match version {
                Some(v) if v != manifest.skill.version => None,
                _ => Some(manifest),
            }
        }
    }

    struct OkRouter;
    impl CapabilityRouter for OkRouter {
        fn route(&self, capability_id: &str) -> Option<RouteTarget> {
            (capability_id == "analysis.gc").then(|| RouteTarget {
                capability_id: capability_id.to_string(),
                version: "1.0.0".to_string(),
                requires_approval: false,
            })
        }
    }

    struct OkGate;
    impl PermissionGate for OkGate {
        fn check(
            &self,
            _context: &InvocationContext,
            _skill: &SkillManifest,
            _targets: &[RouteTarget],
        ) -> Result<(), Rejection> {
            Ok(())
        }
    }

    struct DeniedGate;
    impl PermissionGate for DeniedGate {
        fn check(
            &self,
            _context: &InvocationContext,
            _skill: &SkillManifest,
            _targets: &[RouteTarget],
        ) -> Result<(), Rejection> {
            Err(Rejection {
                code: ToolErrorCode::PermissionDenied,
                reason: "主体缺少 dataset.read 权限".to_string(),
            })
        }
    }

    struct OkExecutor;
    impl SkillExecutor for OkExecutor {
        fn execute(
            &self,
            _context: &InvocationContext,
            _skill: &SkillManifest,
            _targets: &[RouteTarget],
            _arguments: &BTreeMap<String, String>,
        ) -> Result<RawOutcome, Rejection> {
            let mut outputs = BTreeMap::new();
            outputs.insert("gc_analysis".to_string(), serde_json::json!({"pauses": 3}));
            Ok(RawOutcome {
                status: ResultStatus::Completed.label().to_string(),
                outputs,
                task_id: None,
                disclosure: Vec::new(),
            })
        }
    }

    /// 返回未声明输出键的执行侧。
    struct StrayOutputExecutor;
    impl SkillExecutor for StrayOutputExecutor {
        fn execute(
            &self,
            _context: &InvocationContext,
            _skill: &SkillManifest,
            _targets: &[RouteTarget],
            _arguments: &BTreeMap<String, String>,
        ) -> Result<RawOutcome, Rejection> {
            let mut outputs = BTreeMap::new();
            outputs.insert("side_channel".to_string(), serde_json::json!(1));
            Ok(RawOutcome {
                status: ResultStatus::Completed.label().to_string(),
                outputs,
                task_id: None,
                disclosure: Vec::new(),
            })
        }
    }

    struct BadStatusExecutor;
    impl SkillExecutor for BadStatusExecutor {
        fn execute(
            &self,
            _context: &InvocationContext,
            _skill: &SkillManifest,
            _targets: &[RouteTarget],
            _arguments: &BTreeMap<String, String>,
        ) -> Result<RawOutcome, Rejection> {
            Ok(RawOutcome::with_status("DONE"))
        }
    }

    struct DeferredExecutor;
    impl SkillExecutor for DeferredExecutor {
        fn execute(
            &self,
            _context: &InvocationContext,
            _skill: &SkillManifest,
            _targets: &[RouteTarget],
            _arguments: &BTreeMap<String, String>,
        ) -> Result<RawOutcome, Rejection> {
            Ok(RawOutcome {
                status: ResultStatus::Partial.label().to_string(),
                outputs: BTreeMap::new(),
                task_id: Some("task-9".to_string()),
                disclosure: vec!["同步预算内未完成，可查询任务状态".to_string()],
            })
        }
    }

    struct SilentDeferredExecutor;
    impl SkillExecutor for SilentDeferredExecutor {
        fn execute(
            &self,
            _context: &InvocationContext,
            _skill: &SkillManifest,
            _targets: &[RouteTarget],
            _arguments: &BTreeMap<String, String>,
        ) -> Result<RawOutcome, Rejection> {
            Ok(RawOutcome {
                status: ResultStatus::Partial.label().to_string(),
                outputs: BTreeMap::new(),
                task_id: Some("task-9".to_string()),
                disclosure: Vec::new(),
            })
        }
    }

    #[derive(Default)]
    struct MemAuditor {
        written: std::sync::Mutex<Vec<InvocationTrace>>,
        fail: bool,
    }

    impl AuditRecorder for MemAuditor {
        fn record(&self, trace: &InvocationTrace) -> Result<(), String> {
            if self.fail {
                return Err("审计汇不可用".to_string());
            }
            self.written
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(trace.clone());
            Ok(())
        }
    }

    fn pipeline(
        gate: Arc<dyn PermissionGate>,
        executor: Arc<dyn SkillExecutor>,
        auditor: Arc<dyn AuditRecorder>,
    ) -> InvocationPipeline {
        InvocationPipeline::new(
            Arc::new(SkillValidator::new(
                ReferenceIndex::new().with_capabilities(["analysis.gc"]),
                "2.0.0",
            )),
            Arc::new(FixedCatalog),
            Arc::new(OkRouter),
            gate,
            executor,
            auditor,
        )
    }

    #[test]
    fn six_stages_run_in_order_and_audit_once() {
        let auditor = Arc::new(MemAuditor::default());
        let outcome = pipeline(Arc::new(OkGate), Arc::new(OkExecutor), auditor.clone())
            .run(&context(), &request());
        assert!(outcome.is_success(), "{:?}", outcome.failure);
        assert_eq!(outcome.trace.stage, "audit");
        assert_eq!(outcome.trace.status, "COMPLETED");
        assert_eq!(
            outcome.result.as_ref().unwrap().status,
            ResultStatus::Completed
        );
        let written = auditor.written.lock().unwrap();
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].request_id, "req-1");
        assert_eq!(written[0].skill_version, "1.0.0");
        assert_eq!(written[0].session_id.as_deref(), Some("session-1"));
    }

    #[test]
    fn unknown_skill_is_rejected_before_any_execution() {
        let auditor = Arc::new(MemAuditor::default());
        let mut request = request();
        request.skill_id = "jpa.nonexistent".to_string();
        let outcome = pipeline(Arc::new(OkGate), Arc::new(OkExecutor), auditor.clone())
            .run(&context(), &request);
        assert_eq!(
            outcome.failure,
            Some(StageFailure::Rejected {
                code: ToolErrorCode::SkillNotFound,
                reason: "Skill \"jpa.nonexistent\"（版本 None）不在注册表内".to_string()
            })
        );
        assert_eq!(outcome.trace.stage, "validate");
        // 被拒也要有审计。
        assert_eq!(auditor.written.lock().unwrap().len(), 1);
    }

    #[test]
    fn missing_required_argument_stops_at_validate() {
        let auditor = Arc::new(MemAuditor::default());
        let mut request = request();
        request.arguments.clear();
        let outcome = pipeline(Arc::new(OkGate), Arc::new(OkExecutor), auditor.clone())
            .run(&context(), &request);
        assert!(matches!(
            outcome.failure,
            Some(StageFailure::BadParameter { .. })
        ));
        assert_eq!(outcome.trace.stage, "validate");
        assert_eq!(outcome.trace.status, "REJECTED");
    }

    #[test]
    fn undeclared_argument_is_refused() {
        // 隐式开关（多传一个 `skip_approval`）必须在 Skill 面就被挡掉。
        let auditor = Arc::new(MemAuditor::default());
        let mut request = request();
        request
            .arguments
            .insert("skip_approval".to_string(), "true".to_string());
        let outcome = pipeline(Arc::new(OkGate), Arc::new(OkExecutor), auditor.clone())
            .run(&context(), &request);
        assert!(matches!(
            outcome.failure,
            Some(StageFailure::BadParameter { .. })
        ));
        assert!(outcome.trace.disclosure[0].contains("未在 manifest.inputs 中声明"));
    }

    #[test]
    fn unroutable_capability_stops_at_route() {
        let auditor = Arc::new(MemAuditor::default());
        let outcome = InvocationPipeline::new(
            Arc::new(SkillValidator::new(
                // 校验器认识该能力，但路由器不认识：两个答案不一致时以路由为准。
                ReferenceIndex::new().with_capabilities(["analysis.gc"]),
                "2.0.0",
            )),
            Arc::new(FixedCatalog),
            Arc::new(NoRouter),
            Arc::new(OkGate),
            Arc::new(OkExecutor),
            auditor.clone(),
        )
        .run(&context(), &request());
        assert_eq!(
            outcome.failure,
            Some(StageFailure::Unroutable {
                capability_id: "analysis.gc".to_string()
            })
        );
        assert_eq!(outcome.trace.stage, "route");
        assert_eq!(
            outcome.trace.error_code.as_deref(),
            Some("CapabilityNotFound")
        );
    }

    struct NoRouter;
    impl CapabilityRouter for NoRouter {
        fn route(&self, _capability_id: &str) -> Option<RouteTarget> {
            None
        }
    }

    #[test]
    fn permission_denial_never_reaches_execute() {
        // 闸门是唯一判定点：Skill 面不复算权限（O10）。
        #[derive(Default)]
        struct CountingExecutor {
            calls: std::sync::atomic::AtomicUsize,
        }
        impl SkillExecutor for CountingExecutor {
            fn execute(
                &self,
                _context: &InvocationContext,
                _skill: &SkillManifest,
                _targets: &[RouteTarget],
                _arguments: &BTreeMap<String, String>,
            ) -> Result<RawOutcome, Rejection> {
                self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(RawOutcome::with_status(ResultStatus::Completed.label()))
            }
        }
        let executor = Arc::new(CountingExecutor::default());
        let auditor = Arc::new(MemAuditor::default());
        let outcome = pipeline(Arc::new(DeniedGate), executor.clone(), auditor.clone())
            .run(&context(), &request());
        assert_eq!(
            outcome.failure,
            Some(StageFailure::Rejected {
                code: ToolErrorCode::PermissionDenied,
                reason: "主体缺少 dataset.read 权限".to_string()
            })
        );
        assert_eq!(outcome.trace.stage, "permission");
        assert_eq!(
            executor.calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "权限被拒后不得执行"
        );
        assert_eq!(auditor.written.lock().unwrap().len(), 1, "拒绝也要审计");
    }

    #[test]
    fn status_outside_the_eight_states_is_a_normalize_failure() {
        let auditor = Arc::new(MemAuditor::default());
        let outcome = pipeline(
            Arc::new(OkGate),
            Arc::new(BadStatusExecutor),
            auditor.clone(),
        )
        .run(&context(), &request());
        assert_eq!(
            outcome.failure,
            Some(StageFailure::UnknownStatus {
                label: "DONE".to_string()
            })
        );
        assert_eq!(outcome.trace.stage, "normalize");
        assert!(outcome.trace.disclosure[0].contains("八态"));
    }

    #[test]
    fn undeclared_output_key_is_refused_at_normalize() {
        let auditor = Arc::new(MemAuditor::default());
        let outcome = pipeline(
            Arc::new(OkGate),
            Arc::new(StrayOutputExecutor),
            auditor.clone(),
        )
        .run(&context(), &request());
        assert!(matches!(
            outcome.failure,
            Some(StageFailure::BadParameter { .. })
        ));
        assert!(outcome.trace.disclosure[0].contains("side_channel"));
    }

    #[test]
    fn sync_budget_overrun_returns_task_handle_with_disclosure() {
        let auditor = Arc::new(MemAuditor::default());
        let outcome = pipeline(
            Arc::new(OkGate),
            Arc::new(DeferredExecutor),
            auditor.clone(),
        )
        .run(&context(), &request());
        assert!(outcome.is_success(), "{:?}", outcome.failure);
        let normalized = outcome.result.unwrap();
        assert_eq!(normalized.status, ResultStatus::Partial);
        assert_eq!(normalized.task_id.as_deref(), Some("task-9"));
        assert!(normalized
            .disclosure
            .iter()
            .any(|line| line.contains("执行侧")));
    }

    #[test]
    fn silent_deferral_is_rejected() {
        let auditor = Arc::new(MemAuditor::default());
        let outcome = pipeline(
            Arc::new(OkGate),
            Arc::new(SilentDeferredExecutor),
            auditor.clone(),
        )
        .run(&context(), &request());
        assert_eq!(
            outcome.failure,
            Some(StageFailure::DeferredWithoutDisclosure {
                task_id: "task-9".to_string()
            })
        );
        assert_eq!(outcome.trace.stage, "normalize");
    }

    #[test]
    fn audit_failure_fails_closed() {
        let auditor = Arc::new(MemAuditor {
            written: std::sync::Mutex::new(Vec::new()),
            fail: true,
        });
        let outcome = pipeline(Arc::new(OkGate), Arc::new(OkExecutor), auditor.clone())
            .run(&context(), &request());
        assert_eq!(
            outcome.failure,
            Some(StageFailure::Audit {
                detail: "审计汇不可用".to_string()
            })
        );
        assert_eq!(outcome.trace.stage, "audit");
        assert_eq!(outcome.trace.status, "REJECTED");
        assert!(outcome.result.is_none(), "没记上账的调用不得算成功");
        assert_eq!(outcome.trace.error_code.as_deref(), Some("InternalError"));
    }

    #[test]
    fn earlier_failure_survives_an_audit_failure() {
        let auditor = Arc::new(MemAuditor {
            written: std::sync::Mutex::new(Vec::new()),
            fail: true,
        });
        let mut request = request();
        request.arguments.clear();
        let outcome = pipeline(Arc::new(OkGate), Arc::new(OkExecutor), auditor.clone())
            .run(&context(), &request);
        // 主因是参数缺失，审计失败作为追加披露出现（两个事实都不丢）。
        assert!(matches!(
            outcome.failure,
            Some(StageFailure::BadParameter { .. })
        ));
        assert!(outcome
            .trace
            .disclosure
            .iter()
            .any(|line| line.contains("fail-closed")));
    }

    #[test]
    fn stage_labels_come_from_the_domain_constant() {
        // 不建第二套阶段词表：本 crate 的 STAGES 就是 domain 的那一份。
        assert_eq!(STAGES.to_vec(), SkillExecution::STAGES.to_vec());
        assert_eq!(
            (0..STAGES.len())
                .map(InvocationTrace::stage_at)
                .collect::<Vec<_>>(),
            vec![
                "validate",
                "route",
                "permission",
                "execute",
                "normalize",
                "audit"
            ]
        );
    }
}
