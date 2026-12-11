//! §20.1 / §20.2 的任务面 API + 五条恢复路径。
//!
//! # 唯一调度器（本文件的第一条硬约束）
//!
//! 计划 §Stage 7 原文：「`task.rs` 把 `DiagnosticTask` 投给 `jpa-task`（**不建第二套调度器**）」。
//! 落到代码上只有一种解释方式：本层**不持有**任何状态机，也不判断「任务能不能往下走」，
//! 只做两件事——把 §20.1 的请求体转成既有 `TaskDefinition`，再调用
//! [`TaskManager::submit`]。业务态与调度态的对应关系由 `crate::phase` 那一张
//! 纯函数映射表回答（[`to_task_state`] / [`to_diagnostic_phase`]），本层不复制它。
//!
//! # §20.5 八条约束的落点
//!
//! [`API_CONSTRAINTS`] 把八条逐字列成一份可 grep、可断言的清单，每条都在本文件里
//! 有一个明确的判定点（详见常量块的逐项注释）。清单是**闭合**的：拒绝理由只能取
//! 这八个标签之一，因此「因为别的原因被拒」在类型层就写不出来——少了这一层，
//! 八条约束就会退化成文档里的八句话。
//!
//! # 五条恢复路径
//!
//! [`RecoveryTrigger`] 的五个变体对应计划点名的五种中断：幂等重放、用户取消、
//! 采集侧断连、目标退出、磁盘不足。每条都映射到一个既有的 [`CancelReason`] 值，
//! **不自造第六种原因**：`CancelReason` 的七值（含 `Unknown`）是落库与报告的口径，
//! 新增一档就会让已有的枚举基数守护失去意义。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use jpa_domain::diagnostic::{
    AuditRef, CancelReason, DiagnosticPhase, DiagnosticPlan, DiagnosticTask, DiagnosticType,
};
use jpa_kernel::{JvmInstanceId, TaskId, Timestamp, WorkspaceId};
use jpa_task::core::definition::ResourceRequest;
use jpa_task::{
    reserve_disk, CancelEffect, SubmitReceipt, TaskContext, TaskDefinition, TaskManager,
    TaskRecord, TaskState, TaskType,
};

use crate::phase::{task_state_label, to_diagnostic_phase, to_task_state, PHASE_EDGES};
use crate::policy::{check_permission, PermissionCheck, Subject, TracePermission};
use crate::probe::{ProbeLifecycle, ProbeOperation};
use crate::target::JvmTarget;
use crate::{DiagnosticError, SafetyElement, TraceError};

/// 本层 DTO 的契约版本（与 `domain::schema_version()` 无关，单独钉住）。
///
/// 为什么要带：§20.1 的请求体是对外契约，一旦 CLI / Agent 两侧各按自己的理解
/// 补字段，同一个 JSON 在两条链路上就会读成两件事。带号才能让「读不到号」与
/// 「读到旧号」区分开（前者是缺省，后者需要迁移）。
pub const API_SCHEMA_VERSION: u32 = 1;

/// §20.5 的八条约束（逐条对应原文八行）。
///
/// 每一项后面标注它在本文件的落点，避免这变成一份「写在注释里的清单」。
pub const API_CONSTRAINTS: [&str; 8] = [
    "TARGET_IDENTITY_VALIDATION", // create_task 第 1 步 + CallContext::resolve_target
    "TASK_STATE_VALIDATION",      // create_task 第 4 步 + task_view
    "PERMISSION_VALIDATION",      // create_task 第 2 步（§17.3 独立权限）+ 八要素闸门
    "TIME_RANGE_LIMIT",           // create_task 第 3 步 + event_api 的窗口夹取
    "RESPONSE_SIZE_LIMIT",        // Page::clamp_limit + event_api 的返回量上限
    "PAGINATION",                 // Page / PageResult（event_api）+ ProbeListPage（probe_api）
    "AUDIT_RECORDING",            // create_task 第 5 步（GateReport 的审计落点必须已登记）
    "IDEMPOTENCY",                // IdempotencyLedger + create_task 第 6 步
];

/// 单次追踪任务的时长上界（秒）。
///
/// 本层定名而不是抄规范数字：`JPA-05-002 §20.5` 只说「限制查询时间范围」而没给数，
/// 给了数就成了本层的策略（偏差登记里必须写明这是本层的取值）。取 600 秒与
/// `TimeoutPolicy::default()` 的会话级上界同源，避免「API 允许 1 小时、闸门 10 分钟拒」
/// 这种两道闸互相矛盾的形状。
pub const MAX_DURATION_SECS: u64 = 600;

/// 未显式给分页参数时的返回条数。
pub const DEFAULT_PAGE_LIMIT: u32 = 200;

/// 一次请求能要到的最大条数（§20.5「限制返回数据量」的上界）。
pub const MAX_PAGE_LIMIT: u32 = 1_000;

/// §20.1 的 `method_selector` 对象。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MethodSelectorDto {
    /// 全限定类名（可带末尾 `*`）
    pub class_name: String,
    /// 方法名；缺省 = 该类全部方法
    #[serde(default)]
    pub method_name: Option<String>,
    /// 方法描述符；缺省 = 全部重载
    #[serde(default)]
    pub descriptor: Option<String>,
}

/// §20.1 的 `sampling` 对象。
///
/// 不直接用 `crate::probe::SamplingStrategy` 作 DTO 形状：那个枚举的 serde 形态是
/// 内部标签（`{"RateLimited":{"max_events_per_sec":n}}`），而 §20.1 给的是
/// `{"strategy":"RATE_LIMITED"}` 加平铺参数。**词表不变、形状变**，判定仍复用同一个枚举。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SamplingDto {
    /// 策略标签（§20.1 的 `strategy`）
    #[serde(default)]
    pub strategy: String,
    /// `RATE_LIMITED` 的速率上界
    #[serde(default)]
    pub max_events_per_sec: Option<u64>,
    /// `COUNT_SAMPLED` 的抽样分母
    #[serde(default)]
    pub every_n: Option<u64>,
}

impl SamplingDto {
    /// §20.1 出现的策略标签（`RATE_LIMITED` 是示例里唯一给出的一档）。
    pub const SPEC_TAGS: [&'static str; 3] = ["ALL", "RATE_LIMITED", "COUNT_SAMPLED"];

    /// 解析成内部策略。
    ///
    /// 三处**必须**落到 `Unspecified` 而不是猜一个：标签不认识、`RATE_LIMITED` 没给
    /// 速率上界、`COUNT_SAMPLED` 的 `every_n = 0`。前一个是读不懂，后两个是「限流」
    /// 这个词被说出口却没有数值——把它读成「不限」等于把拒绝变成放行
    /// （`SamplingStrategy::Unspecified` 的字段注释正是这条纪律）。
    #[must_use]
    pub fn to_strategy(&self) -> crate::probe::SamplingStrategy {
        use crate::probe::SamplingStrategy;
        match self.strategy.as_str() {
            "ALL" if self.max_events_per_sec.is_none() && self.every_n.is_none() => {
                SamplingStrategy::All
            }
            "RATE_LIMITED" => match self.max_events_per_sec {
                Some(rate) => SamplingStrategy::RateLimited {
                    max_events_per_sec: rate,
                },
                None => SamplingStrategy::Unspecified,
            },
            "COUNT_SAMPLED" => match self.every_n {
                Some(every_n) if every_n > 0 => SamplingStrategy::CountSampled { every_n },
                _ => SamplingStrategy::Unspecified,
            },
            _ => SamplingStrategy::Unspecified,
        }
    }
}

/// §20.1 的请求体。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TraceTaskRequest {
    /// 契约版本；缺省 = 未标注（`None` 与 `Some(0)` 都不算当前版本）
    #[serde(default)]
    pub schema_version: Option<u32>,
    /// 客户端幂等键（§20.5 第 8 条）；缺省时由内容推导
    #[serde(default)]
    pub idempotency_key: Option<String>,
    /// 目标 JVM 实例身份（**不是** PID）
    #[serde(default)]
    pub target_jvm_instance_id: Option<String>,
    /// 方法选择意图
    pub method_selector: MethodSelectorDto,
    /// 事件类别（§20.1 `events`，未知标签落 `Unknown` 而不是被丢弃）
    #[serde(default)]
    pub events: Vec<crate::probe::MethodEventKind>,
    /// 采样策略
    #[serde(default)]
    pub sampling: SamplingDto,
    /// 追踪时长（秒，§20.1 `duration`）
    #[serde(default)]
    pub duration: u64,
}

impl TraceTaskRequest {
    /// §20.1 示例的六个字段一次交齐（`schema_version` 由本层盖章）。
    #[must_use]
    pub fn new(
        target_jvm_instance_id: impl Into<String>,
        selector: MethodSelectorDto,
        events: Vec<crate::probe::MethodEventKind>,
        sampling: SamplingDto,
        duration: u64,
    ) -> Self {
        Self {
            schema_version: Some(API_SCHEMA_VERSION),
            idempotency_key: None,
            target_jvm_instance_id: Some(target_jvm_instance_id.into()),
            method_selector: selector,
            events,
            sampling,
            duration,
        }
    }

    /// 时长是否落在本层允许的窗口内（0 与超限都算否）。
    #[must_use]
    pub const fn duration_within_limit(&self) -> bool {
        self.duration > 0 && self.duration <= MAX_DURATION_SECS
    }

    /// 请求里的实例身份是否与目标一致。
    ///
    /// 三条拒绝路径分开写：没给身份、身份读不懂、身份与已解析目标不符。
    /// 合成一条就会在报告里丢掉「用户说的是另一个 JVM」这一关键信息。
    #[must_use]
    pub fn matches_target(&self, target: &JvmTarget) -> Option<TargetIdentityVerdict> {
        let text = self.target_jvm_instance_id.as_deref()?;
        let Ok(parsed) = JvmInstanceId::parse(text) else {
            return Some(TargetIdentityVerdict::Unparseable);
        };
        Some(match target.instance_id.as_ref() {
            Some(actual) if *actual == parsed => TargetIdentityVerdict::Matched,
            Some(_) => TargetIdentityVerdict::Mismatched,
            None => TargetIdentityVerdict::TargetUnidentified,
        })
    }

    /// 事件列表里是否混入了读不懂的标签。
    #[must_use]
    pub fn has_unrecognized_event(&self) -> bool {
        self.events.iter().any(|kind| !kind.is_requested())
    }
}

/// 目标身份校验的四种结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetIdentityVerdict {
    /// 请求身份与目标一致
    Matched,
    /// 请求给了身份，但与已解析目标不是同一个 JVM
    Mismatched,
    /// 请求给了身份，但目标侧至今没认出实例身份（无从校验）
    TargetUnidentified,
    /// 请求给出的身份串不是合法 UUID
    Unparseable,
}

impl TargetIdentityVerdict {
    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            TargetIdentityVerdict::Matched => "MATCHED",
            TargetIdentityVerdict::Mismatched => "MISMATCHED",
            TargetIdentityVerdict::TargetUnidentified => "TARGET_UNIDENTIFIED",
            TargetIdentityVerdict::Unparseable => "UNPARSEABLE",
        }
    }
    /// 人读理由（三种拒绝各说各的：「比不了」与「不一样」与「读不懂」要用户做的事不同）。
    #[must_use]
    pub const fn explain(self) -> &'static str {
        match self {
            TargetIdentityVerdict::Matched => "请求身份与已解析目标一致",
            TargetIdentityVerdict::Mismatched => {
                "请求里的实例身份与已解析目标不是同一个 JVM，不得改投"
            }
            TargetIdentityVerdict::TargetUnidentified => {
                "目标侧尚未认出 JVM 实例身份，本次比对无从校验而不是不匹配"
            }
            TargetIdentityVerdict::Unparseable => "请求里的实例身份不是合法 UUID，无法参与比对",
        }
    }
}

/// 一次 API 调用的输入（§20.5 的判定素材一次交齐）。
///
/// 刻意不收 `&mut`：八要素闸门与探针台账的可重入性由调用方掌握，本层拿可变引用
/// 只会把「谁负责落审计」这件事模糊掉。
pub struct CallContext<'a> {
    /// 目标（已由 `target::resolver` 校验过环境档）
    pub target: &'a JvmTarget,
    /// 已装配的计划（预算与影响评估的唯一来源）
    pub plan: &'a DiagnosticPlan,
    /// 出示的 §17.3 权限集
    pub granted: &'a [TracePermission],
    /// 发起主体
    pub subject: &'a Subject,
    /// 工作区
    pub workspace: WorkspaceId,
    /// 判定时刻（墙上时钟毫秒；不由本层取 `now()`，否则用例无法稳定复现）
    pub now_millis: i64,
}

/// 一次 API 拒绝：约束标签 + 可上抛的错误。
///
/// `constraint` 取自 [`API_CONSTRAINTS`] 而不是自由字符串：调用方要能按约束聚合
/// 统计「哪一条最常拦人」，自由字符串会把这件事变成 grep 文档。
#[derive(Debug)]
pub struct ApiRejection {
    /// 被违反的 §20.5 约束
    pub constraint: &'static str,
    /// 承载拒绝语义的错误（kind / exit_code 由要素自己决定，本层不重判）
    pub error: TraceError,
}

impl ApiRejection {
    pub(crate) fn new(constraint: &'static str, error: TraceError) -> Self {
        Self { constraint, error }
    }

    /// 由某个安全要素产出的拒绝（八要素的拒绝在 API 面统一收成 `PERMISSION_VALIDATION`
    /// 之外的对应约束，见 [`Self::constraint_for_element`]）。
    pub(crate) fn from_element(element: SafetyElement, message: impl Into<String>) -> Self {
        Self::new(
            Self::constraint_for_element(element),
            DiagnosticError::refuse(element, message).into_error(),
        )
    }

    /// 八要素 → §20.5 约束的映射。
    ///
    /// 两张词表都保留而不合并：`SafetyElement` 回答「闸门哪一环拒的」，
    /// `API_CONSTRAINTS` 回答「对外说违反了哪条约束」。合成一套就会让
    /// 「审计没落上」与「预算超限」在客户端看来是同一件事。
    #[must_use]
    pub const fn constraint_for_element(element: SafetyElement) -> &'static str {
        match element {
            SafetyElement::UserAuthorization => "PERMISSION_VALIDATION",
            SafetyElement::PermissionCheck => "PERMISSION_VALIDATION",
            SafetyElement::ResourceBudget => "RESPONSE_SIZE_LIMIT",
            SafetyElement::ImpactAssessment => "TARGET_IDENTITY_VALIDATION",
            SafetyElement::OperationAudit => "AUDIT_RECORDING",
            SafetyElement::Timeout => "TIME_RANGE_LIMIT",
            SafetyElement::Cancellation => "TASK_STATE_VALIDATION",
            SafetyElement::SafeStop => "TASK_STATE_VALIDATION",
            SafetyElement::Unknown => "TASK_STATE_VALIDATION",
        }
    }

    /// 拒绝文本（进 CLI / 报告）。
    #[must_use]
    pub fn message(&self) -> String {
        self.error.summary().to_string()
    }
}

impl std::fmt::Display for ApiRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "[{}] {}", self.constraint, self.message())
    }
}

/// 幂等台账（§20.5 第 8 条）。
///
/// 键 → 首次提交拿到的 `TaskId`。**只记不删**：删掉就等于允许同一意图再建一个任务，
/// 而幂等键的意义正是「重试不要产生第二份」。生命周期与诊断会话同寿，由调用方持有。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct IdempotencyLedger {
    by_key: BTreeMap<String, TaskId>,
}

impl IdempotencyLedger {
    /// 空台账。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 查已登记的任务。
    #[must_use]
    pub fn get(&self, key: &str) -> Option<TaskId> {
        self.by_key.get(key).cloned()
    }

    /// 登记一次提交。返回 `false` 表示键已存在（此时 `get` 给出首次的任务身份）。
    pub fn record(&mut self, key: impl Into<String>, task_id: TaskId) -> bool {
        use std::collections::btree_map::Entry;
        match self.by_key.entry(key.into()) {
            Entry::Vacant(slot) => {
                slot.insert(task_id);
                true
            }
            Entry::Occupied(_) => false,
        }
    }

    /// 已登记的键数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_key.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }
}

/// 无显式幂等键时由请求内容推导的键。
///
/// 推导而不是拒绝：客户端忘带键是常态，而「没有键」不等于「可以重复建任务」。
/// 同一份请求体（目标 + 选择器 + 事件集 + 采样 + 时长）必然推导出同一个键，于是
/// 重试仍然命中台账。事件集与采样都按**规范顺序**参与，避免仅因数组顺序不同
/// 就产生两个键（那等于把一次重试变成两次装载）。
#[must_use]
pub fn derive_idempotency_key(request: &TraceTaskRequest) -> String {
    let mut events: Vec<&str> = request.events.iter().map(|kind| kind.label()).collect();
    events.sort_unstable();
    events.dedup();
    format!(
        "{}|{}#{}{}|{}|{}|{}",
        request.target_jvm_instance_id.as_deref().unwrap_or("UNSET"),
        request.method_selector.class_name,
        request
            .method_selector
            .method_name
            .as_deref()
            .unwrap_or("*"),
        request.method_selector.descriptor.as_deref().unwrap_or(""),
        events.join(","),
        crate::audit::describe_sampling(request.sampling.to_strategy()),
        request.duration,
    )
}

impl TraceTaskRequest {
    /// 本次请求实际使用的幂等键（显式键优先；空串键视为没给）。
    #[must_use]
    pub fn idempotency_key(&self) -> String {
        match self.idempotency_key.as_deref() {
            Some(key) if !key.trim().is_empty() => key.to_string(),
            _ => derive_idempotency_key(self),
        }
    }
}

/// 一次任务创建/重放的凭证。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskReceipt {
    /// 业务任务（`task_ref` 已回填）
    pub task: DiagnosticTask,
    /// 调度侧身份
    pub task_id: TaskId,
    /// 提交后的调度态
    pub state: TaskState,
    /// 准入结论标签（重放路径为 `REPLAYED`，不是某次真实准入）
    pub admission: &'static str,
    /// 本次是否为幂等重放
    pub replayed: bool,
    /// 审计落点
    pub audit: AuditRef,
}

impl TaskReceipt {
    /// 业务态（由调度态经唯一映射表反查；重放路径上两者都来自同一条 `TaskRecord`）。
    #[must_use]
    pub fn phase(&self) -> DiagnosticPhase {
        self.task.phase
    }

    /// 调度态是否与本层认定的业务态一致（映射表漂移的探测器）。
    #[must_use]
    pub fn state_agrees_with_phase(&self) -> bool {
        to_task_state(self.task.phase) == Some(self.state)
    }
}

/// 由计划导出调度侧资源申请。
///
/// 只把计划里**真有**的数字搬过去：计划没有内存项，就沿用 `minimal()` 的保守值并
/// 在返回值里保持可见，而不是拿产物字节冒充内存需求（那是伪造一个没测过的量）。
#[must_use]
pub fn resource_request_for(plan: &DiagnosticPlan) -> ResourceRequest {
    let mut request = ResourceRequest::minimal();
    if let Some(bytes) = plan.budget.max_artifact_bytes {
        request.disk_bytes = bytes;
    }
    request
}

/// 由计划导出任务定义（`TaskType::Diagnostic` 是本层唯一的任务类型）。
///
/// 时长同时写进三处不是冗余：`timeout` 管单次执行、`overall_deadline` 管含重试的总量、
/// `plan.duration_ms` 管业务口径。三者必须同源，否则「API 说 60 秒、调度说 30 秒」。
pub fn task_definition_for(
    request: &TraceTaskRequest,
    plan: &DiagnosticPlan,
    target: &JvmTarget,
) -> Result<TaskDefinition, TraceError> {
    let instance_id = target
        .instance_id
        .ok_or_else(|| DiagnosticError::refuse(SafetyElement::ImpactAssessment,
            "目标尚未认出 JVM 实例身份：`TaskType::Diagnostic` 必须绑定实例，不绑定就会让一个诊断任务在报告里指向一个说不清的进程"
        ).into_error())?;
    let mut definition = TaskDefinition::new(
        TaskType::Diagnostic,
        format!(
            "method-trace {} {}",
            target.display_name, request.method_selector.class_name
        ),
    );
    definition.jvm_instance_id = Some(instance_id);
    // `kernel::Duration` 是带单位的 i64 纳秒，不接受 `std::time::Duration`：
    // 把秒数换成纳秒一旦溢出就拒，而不是夹到最大值——一个被静默夹小的超时
    // 会让「跑满 600 s」的任务在 0 s 就被 kill，比直接拒绝更难查。
    let secs = i64::try_from(request.duration).map_err(|_| {
        DiagnosticError::refuse(
            SafetyElement::Timeout,
            "请求时长超出 i64 秒可表示范围，无法换算成内核时长",
        )
        .into_error()
    })?;
    let timeout = jpa_kernel::Duration::from_secs(secs).map_err(|error| {
        DiagnosticError::wrap(
            SafetyElement::Timeout,
            jpa_kernel::JpaError::invalid_input(error.to_string()),
        )
        .into_error()
    })?;
    definition.timeout = Some(timeout);
    definition.overall_deadline = Some(timeout);
    definition.resource_request = resource_request_for(plan);
    Ok(definition)
}

/// §20.1 的入口：校验 → 闸门 → 投递 → 记账。
///
/// 六个步骤的顺序是**有意的**：先做不需要成本的比对（身份、时长、权限），再查
/// 幂等台账（重放连闸门都不用跑），最后才落八要素与提交。反过来会让一次重放
/// 白跑一遍八要素，还会在审计链上留下两条同等级的准入判定。
#[allow(clippy::too_many_lines)]
pub fn create_task(
    manager: &TaskManager,
    gate: &crate::policy::GateReport,
    idempotency: &mut IdempotencyLedger,
    request: &TraceTaskRequest,
    call: &CallContext<'_>,
) -> Result<TaskReceipt, ApiRejection> {
    // 1 TARGET_IDENTITY_VALIDATION：请求身份必须给出、可读、且与已解析目标一致。
    match request.matches_target(call.target) {
        Some(TargetIdentityVerdict::Matched) => {}
        Some(verdict) => {
            return Err(ApiRejection::new(
                "TARGET_IDENTITY_VALIDATION",
                DiagnosticError::refuse(
                    SafetyElement::ImpactAssessment,
                    format!(
                        "目标身份校验未过（{}）：{}",
                        verdict.label(),
                        verdict.explain()
                    ),
                )
                .into_error(),
            ));
        }
        None => {
            return Err(ApiRejection::new(
                "TARGET_IDENTITY_VALIDATION",
                DiagnosticError::refuse(
                    SafetyElement::ImpactAssessment,
                    "请求未给出 target_jvm_instance_id：不得按 PID 猜一个目标",
                )
                .into_error(),
            ));
        }
    }
    // 2 PERMISSION_VALIDATION：§17.3 的独立权限先行（创建任务必然要装探针）。
    match check_permission(call.granted, ProbeOperation::Install) {
        PermissionCheck::Granted { .. } => {}
        PermissionCheck::Missing { permission } => {
            return Err(ApiRejection::new(
                "PERMISSION_VALIDATION",
                DiagnosticError::refuse(
                    SafetyElement::PermissionCheck,
                    format!("缺少 {}：创建追踪任务与装载探针同级", permission.label()),
                )
                .into_error(),
            ));
        }
        PermissionCheck::Unmappable { operation } => {
            return Err(ApiRejection::new(
                "PERMISSION_VALIDATION",
                DiagnosticError::refuse(
                    SafetyElement::PermissionCheck,
                    format!("操作 {operation:?} 落在权限兜底档：未知动作不得被授权"),
                )
                .into_error(),
            ));
        }
    }
    if !request.events.is_empty() && request.has_unrecognized_event() {
        return Err(ApiRejection::new(
            "PERMISSION_VALIDATION",
            DiagnosticError::refuse(
                SafetyElement::PermissionCheck,
                "事件类别里出现 UNKNOWN：读不懂的标签不得当作 ENTRY/EXIT/EXCEPTION 之一授权采集",
            )
            .into_error(),
        ));
    }
    // 3 TIME_RANGE_LIMIT：时长为正且不超上界；与计划的口径必须一致。
    if !request.duration_within_limit() {
        return Err(ApiRejection::new(
            "TIME_RANGE_LIMIT",
            DiagnosticError::refuse(
                SafetyElement::Timeout,
                format!(
                    "追踪时长 {} 秒不在 (0, {MAX_DURATION_SECS}] 内",
                    request.duration
                ),
            )
            .into_error(),
        ));
    }
    if let Some(plan_ms) = call.plan.duration_ms {
        if plan_ms / 1_000 != request.duration {
            return Err(ApiRejection::new(
                "TIME_RANGE_LIMIT",
                DiagnosticError::refuse(
                    SafetyElement::Timeout,
                    format!(
                        "请求时长 {secs} 秒与计划时长 {plan_ms} 毫秒不符：同一件事不得有两个数字",
                        secs = request.duration
                    ),
                )
                .into_error(),
            ));
        }
    }
    // 4 TASK_STATE_VALIDATION：业务侧前置（授权痕迹 + 影响评估）与八要素闸门结论。
    if !gate.is_admitted() {
        let refusal = gate
            .first_refusal()
            .map(|verdict| {
                format!(
                    "{:?}：{}",
                    verdict.element,
                    verdict.reason().unwrap_or_default()
                )
            })
            .unwrap_or_else(|| "闸门判红但说不出哪一环".to_string());
        return Err(ApiRejection::from_element(
            gate.first_refusal()
                .map(|verdict| verdict.element)
                .unwrap_or(SafetyElement::Unknown),
            format!("八要素闸门未放行：{refusal}"),
        ));
    }
    let mut draft = DiagnosticTask::new(
        DiagnosticType::MethodTracing,
        call.plan.clone(),
        Timestamp::from_unix_millis(call.now_millis),
    );
    // §4.8 要判的是「本次要执行的影响档与授权痕迹」，因此必须先回填再判：
    // `DiagnosticTask::new` 交出的空壳恒为 `impact = UNKNOWN` + `authorization = pending`，
    // 先判后回填会让每一条创建请求都被同一条理由拒掉，这道闸门就形同虚设。
    // 影响档的唯一来源是计划的 `risk_assessment`（§8.1）——本层不替计划现推一个
    // （那是 `planning::estimate_impact` 的职责），没估就是没估，按「未评估一律挡」拒。
    match call.plan.risk_assessment.clone() {
        Some(impact) => draft.impact = impact,
        None => {
            return Err(ApiRejection::new(
                "TASK_STATE_VALIDATION",
                DiagnosticError::refuse(
                    SafetyElement::ImpactAssessment,
                    "计划未携带风险评估：先用 `planning::estimate_impact` 推出 TargetImpact 再建任务，本层不替计划猜一个影响档",
                )
                .into_error(),
            ));
        }
    }
    draft.authorization = gate.authorization.clone();
    if draft.blocked_by_impact() {
        return Err(ApiRejection::new(
            "TASK_STATE_VALIDATION",
            DiagnosticError::refuse(
                SafetyElement::ImpactAssessment,
                format!(
                    "任务的影响评估挡住执行：影响档 {} 未评估或需事前授权而无授权痕迹",
                    draft.impact.severity.label()
                ),
            )
            .into_error(),
        ));
    }
    // 5 AUDIT_RECORDING：闸门必须已经把结论落到审计链上，否则这次放行没有凭据。
    if !gate.audit.is_recorded() {
        return Err(ApiRejection::new(
            "AUDIT_RECORDING",
            DiagnosticError::refuse(
                SafetyElement::OperationAudit,
                "闸门结论没有审计落点：一条没落链的放行等于没审计",
            )
            .into_error(),
        ));
    }
    // 6 IDEMPOTENCY：同键命中时**不再提交**，但要回查任务仍然存在。
    let key = request.idempotency_key();
    if let Some(existing) = idempotency.get(&key) {
        let record = manager
            .status(existing)
            .map_err(|error| ApiRejection::new("TASK_STATE_VALIDATION", error))?;
        let phase = to_diagnostic_phase(record.state).map_err(|error| {
            ApiRejection::new(
                "TASK_STATE_VALIDATION",
                DiagnosticError::wrap(
                    SafetyElement::Unknown,
                    jpa_kernel::JpaError::invalid_input(format!(
                        "幂等重放命中的任务状态 {} 反查不到业务态：{}",
                        task_state_label(record.state),
                        error.escalate().explain()
                    )),
                )
                .into_error(),
            )
        })?;
        let mut task = draft;
        task.task_ref = Some(existing);
        task.phase = phase;
        task.observed_pid = Some(call.target.pid);
        task.security_context.principal = Some(call.subject.principal.clone());
        task.audit = gate.audit.clone();
        return Ok(TaskReceipt {
            task,
            task_id: existing,
            state: record.state,
            admission: "REPLAYED",
            replayed: true,
            audit: gate.audit.clone(),
        });
    }

    let definition = task_definition_for(request, call.plan, call.target)
        .map_err(|error| ApiRejection::new("TASK_STATE_VALIDATION", error))?;
    let context =
        TaskContext::new(definition.task_id, call.workspace).with_trace(jpa_kernel::TraceId::new());
    let receipt: SubmitReceipt = manager
        .submit(definition, context)
        .map_err(|error| ApiRejection::new("TASK_STATE_VALIDATION", error))?;
    idempotency.record(key, receipt.task_id);

    let mut task = draft;
    task.task_ref = Some(receipt.task_id);
    task.phase = to_diagnostic_phase(receipt.state).map_err(|error| {
        ApiRejection::new(
            "TASK_STATE_VALIDATION",
            DiagnosticError::wrap(
                SafetyElement::Unknown,
                jpa_kernel::JpaError::invalid_input(format!(
                    "提交态反查失败：{}",
                    error.escalate().explain()
                )),
            )
            .into_error(),
        )
    })?;
    task.observed_pid = Some(call.target.pid);
    task.security_context.principal = Some(call.subject.principal.clone());
    task.audit = gate.audit.clone();
    Ok(TaskReceipt {
        task,
        task_id: receipt.task_id,
        state: receipt.state,
        admission: receipt.admission,
        replayed: false,
        audit: gate.audit.clone(),
    })
}

/// §20.2 的响应视图。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskView {
    /// 契约版本
    pub schema_version: u32,
    /// 业务任务身份
    pub task_id: String,
    /// 调度任务身份（`None` = 尚未投递）
    pub task_ref: Option<String>,
    /// 业务态标签
    pub phase: String,
    /// 调度态标签
    pub scheduler_state: String,
    /// 两态是否由同一张映射表连起来
    pub states_agree: bool,
    /// 已完成的绝对量（不是百分比：§6.4 的进度口径里总量可未知）
    pub done: u64,
    /// 当前阶段/动作描述
    pub current_operation: String,
    /// 取消原因（仅 `CANCELLED` 有语义）
    pub cancel_reason: Option<String>,
    /// 取消的用户口径三径（`None` = 原因未记录，必须显式披露）
    pub cancel_route: Option<&'static str>,
    /// 错误码文本
    pub error_code: Option<String>,
    /// 结果引用（首个，与落库列同口径）
    pub primary_result: Option<String>,
    /// 结果引用总数（首个不够看时给数量）
    pub result_count: usize,
    /// 审计是否已落
    pub audited: bool,
}

/// 由任务记录 + 业务任务导出 §20.2 视图。
///
/// 两态各自取词而不是只报一个：用户问的是「我的诊断到哪一步了」（业务态），
/// 排障问的是「调度器为什么没动」（调度态），只留一个必然有人猜。
pub fn task_view(record: &TaskRecord, task: &DiagnosticTask) -> Result<TaskView, TraceError> {
    let mapped = to_diagnostic_phase(record.state).map_err(|error| {
        DiagnosticError::wrap(
            SafetyElement::Unknown,
            jpa_kernel::JpaError::invalid_input(format!(
                "调度态 {} 反查业务态失败：{}",
                task_state_label(record.state),
                error.escalate().explain()
            )),
        )
        .into_error()
    })?;
    let route = task
        .cancel_reason
        .and_then(crate::policy::cancellation_route_of);
    Ok(TaskView {
        schema_version: API_SCHEMA_VERSION,
        task_id: task.task_id.to_string(),
        task_ref: task.task_ref.as_ref().map(ToString::to_string),
        phase: mapped.label().to_string(),
        scheduler_state: task_state_label(record.state).to_string(),
        states_agree: to_task_state(task.phase) == Some(record.state),
        done: record.progress.completed_units,
        current_operation: record
            .progress
            .current_operation
            .clone()
            .unwrap_or_else(|| record.progress.stage.clone()),
        cancel_reason: task.cancel_reason.map(|reason| reason.label().to_string()),
        cancel_route: route.map(crate::policy::CancellationRoute::label),
        error_code: task.error_code.clone(),
        primary_result: task.primary_result_reference().map(str::to_string),
        result_count: task.result_references.len(),
        audited: task.audit.is_recorded(),
    })
}

/// 计划点名的五种恢复路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryTrigger {
    /// 客户端带同一幂等键重放
    ReplayedSubmit {
        /// 命中的键
        key: String,
    },
    /// 用户取消
    UserCancel,
    /// 采集侧断连（Bridge 退出、agent 失联）
    Disconnect,
    /// 目标 JVM 退出或 PID 复用
    TargetExit,
    /// 磁盘不足（写前判定，不是写失败后回滚）
    DiskShort {
        /// 产物写入目录
        path: PathBuf,
        /// 申请写入字节
        needed_bytes: u64,
        /// 写前水位
        watermark_bytes: u64,
    },
}

impl RecoveryTrigger {
    /// 该路径对应的取消原因（重放路径没有取消，故为 `None`）。
    #[must_use]
    pub const fn cancel_reason(&self) -> Option<CancelReason> {
        match self {
            RecoveryTrigger::ReplayedSubmit { .. } => None,
            RecoveryTrigger::UserCancel => Some(CancelReason::UserRequested),
            RecoveryTrigger::Disconnect => Some(CancelReason::CollectorFault),
            RecoveryTrigger::TargetExit => Some(CancelReason::IdentityChanged),
            RecoveryTrigger::DiskShort { .. } => Some(CancelReason::BudgetExceeded),
        }
    }

    /// 路径标签（进审计与报告）。
    pub const fn label(&self) -> &'static str {
        match self {
            RecoveryTrigger::ReplayedSubmit { .. } => "IDEMPOTENT_REPLAY",
            RecoveryTrigger::UserCancel => "USER_CANCEL",
            RecoveryTrigger::Disconnect => "COLLECTOR_DISCONNECT",
            RecoveryTrigger::TargetExit => "TARGET_EXIT",
            RecoveryTrigger::DiskShort { .. } => "DISK_SHORTFALL",
        }
    }
}

/// 一次恢复的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryOutcome {
    /// 走的是哪条路径
    pub path: &'static str,
    /// 取消原因标签（重放为 `None`）
    pub cancel_reason: Option<&'static str>,
    /// 调度侧取消效果标签（`None` = 未触发取消）
    pub cancel_effect: Option<&'static str>,
    /// 恢复后的调度态
    pub state: &'static str,
    /// 是否为「非人为」中断（报告必须与用户主动取消区分）
    pub unilateral: bool,
    /// 是否只能给出部分结论
    pub partial: bool,
    /// 取消时仍处于「在产」状态的探针数（重放路径恒为 0）
    ///
    /// 这一项与 [`Self::partial`] 分开计：「执行体还没让出」与「探针还挂在目标上」
    /// 是两条不同的残留，合成一条就答不出「要不要再去拆一次」。
    pub residual_probes: u64,
    /// 人读披露（缺口是什么、为什么缺）
    pub disclosure: String,
}

impl RecoveryOutcome {
    /// 是否存在必须向用户披露的缺口。
    #[must_use]
    pub fn needs_disclosure(&self) -> bool {
        self.partial || self.cancel_reason == Some(CancelReason::Unknown.label())
    }
}

/// 五条恢复路径的统一入口。
///
/// 两条纪律写在代码里而不是文档里：
/// 1. **磁盘判定必须实测**——[`jpa_task::reserve_disk`] 读真实余量，本函数不接受
///    调用方直接递来一个「我觉得够」的布尔值；
/// 2. **取消不等于已停**——`CancelEffect::Signalled` 只是发出协作信号，
///    此时 `partial = true` 且态为 `CANCELLING`，谎报成已取消会让残留探针隐形。
pub fn handle_recovery(
    manager: &TaskManager,
    lifecycle: &ProbeLifecycle,
    task_id: TaskId,
    trigger: &RecoveryTrigger,
    now_millis: i64,
) -> Result<RecoveryOutcome, TraceError> {
    let _ = now_millis;
    if let RecoveryTrigger::ReplayedSubmit { key } = trigger {
        let record = manager.status(task_id)?;
        return Ok(RecoveryOutcome {
            path: trigger.label(),
            cancel_reason: None,
            cancel_effect: None,
            state: task_state_label(record.state),
            unilateral: false,
            partial: false,
            residual_probes: 0,
            disclosure: format!(
                "幂等键 {key} 命中既有任务 {}，未产生第二次提交",
                record.definition.name
            ),
        });
    }
    // 磁盘路径先判：没到「不足」就原样返回，不把一次误判变成取消。
    if let RecoveryTrigger::DiskShort {
        path,
        needed_bytes,
        watermark_bytes,
    } = trigger
    {
        let reservation = reserve_disk(path.as_path(), *needed_bytes, *watermark_bytes)?;
        if reservation.granted() {
            let record = manager.status(task_id)?;
            return Ok(RecoveryOutcome {
                path: trigger.label(),
                cancel_reason: None,
                cancel_effect: None,
                state: task_state_label(record.state),
                unilateral: false,
                partial: false,
                // 未取消就谈不上「残留」：探针仍在产事件是预期行为，不是需要再去拆一次的遗留。
                residual_probes: 0,
                disclosure: format!(
                    "{} 上可写 {} 字节，足以容纳 {} 字节申请，任务继续",
                    path.display(),
                    reservation.remaining(),
                    needed_bytes
                ),
            });
        }
    }
    // 探针台账必须被看过一眼：一个还在产事件的探针在任务取消后不会自己消失，
    // 不把它写进披露文本，报告就会留下一句「任务已取消」而目标侧仍在被重写。
    let producing = lifecycle.producing();
    let reason = trigger
        .cancel_reason()
        .expect("上面已排除重放路径，其余四条都带取消原因");
    // 已是终态就不再发第二次取消信号：同一次中断被多个触发源先后报上来（断连后
    // 目标又退出）是常态而不是异常，而 `TaskManager::cancel` 会按非法转换拒。
    // 直接上抛会让第二次恢复变成一句「状态 CANCELLED 不可取消」，而用户真正要看的
    // 「还剩几个探针没拆」会随错误一起丢。因此这里当幂等空操作交出，探针照旧清点。
    let existing = manager.status(task_id)?;
    if existing.state.is_terminal() {
        let residual = !producing.is_empty();
        return Ok(RecoveryOutcome {
            path: trigger.label(),
            cancel_reason: Some(reason.label()),
            cancel_effect: Some("ALREADY_TERMINAL"),
            state: task_state_label(existing.state),
            unilateral: reason.is_unilateral(),
            partial: residual,
            residual_probes: producing.len() as u64,
            disclosure: format!(
                "任务已是终态 {}，未再发第二次取消信号；{}",
                task_state_label(existing.state),
                disclosure_of(trigger, residual)
            ),
        });
    }
    let effect = manager.cancel(task_id, reason.label())?;
    let record = manager.status(task_id)?;
    let unilateral = reason.is_unilateral();
    let partial = matches!(effect, CancelEffect::Signalled) || !producing.is_empty();
    Ok(RecoveryOutcome {
        path: trigger.label(),
        cancel_reason: Some(reason.label()),
        cancel_effect: Some(effect.label()),
        state: task_state_label(record.state),
        unilateral,
        partial,
        residual_probes: producing.len() as u64,
        disclosure: disclosure_of(trigger, partial),
    })
}

/// 恢复结论的人读文本（按路径分述，因为四条要用户做的事不同）。
fn disclosure_of(trigger: &RecoveryTrigger, partial: bool) -> String {
    let tail = if partial {
        "仍有残留需要核对（执行体未让出或探针未拆）"
    } else {
        "任务已终结且无残留"
    };
    match trigger {
        RecoveryTrigger::DiskShort {
            path, needed_bytes, ..
        } => format!(
            "{} 写前判定不足（需 {needed_bytes} 字节），产物按部分完成处理：{tail}",
            path.display()
        ),
        RecoveryTrigger::Disconnect => format!("采集侧断连：{tail}"),
        RecoveryTrigger::TargetExit => {
            format!("目标已退出或 PID 复用：不再重试装载，{tail}")
        }
        RecoveryTrigger::UserCancel => format!("用户取消：{tail}"),
        RecoveryTrigger::ReplayedSubmit { .. } => "幂等重放：未产生第二次提交".to_string(),
    }
}

/// 该业务态是否允许直接落到目标业务态（复用 `crate::phase` 的边表，不另立一份）。
#[must_use]
pub fn phase_edge_legal(from: DiagnosticPhase, to: DiagnosticPhase) -> bool {
    PHASE_EDGES.contains(&(from, to))
}

/// 目标身份是否可作为任务绑定（供 `probe_api` 复用同一条判据）。
#[must_use]
pub fn target_is_bindable(target: &JvmTarget) -> bool {
    target.instance_id.is_some()
}

/// 路径判定用的磁盘检查（暴露给用例，避免用例自己去 stat 文件系统）。
#[must_use]
pub fn disk_headroom_ok(path: &Path, needed_bytes: u64, watermark_bytes: u64) -> Option<bool> {
    reserve_disk(path, needed_bytes, watermark_bytes)
        .map(|reservation| reservation.granted())
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{ElementVerdict, GateReport};
    use crate::probe::MethodEventKind;
    use jpa_domain::diagnostic::{AuthorizationRef, StopConditions};
    use jpa_kernel::JpaError;
    use jpa_task::core::definition::TaskPriority;
    use jpa_task::worker::WorkerHost;
    use jpa_task::{FairnessPolicy, ResourceBudget, ResourceQuota};
    use jpa_task::{InMemoryTaskRepository, TaskFilter};

    fn instance() -> JvmInstanceId {
        JvmInstanceId::new()
    }

    fn target(identified: bool) -> JvmTarget {
        let instance_id = instance();
        let text = instance_id.to_string();
        if identified {
            JvmTarget::identified(
                4321,
                instance_id,
                1_700_000_000_000,
                501,
                "order-service",
                jpa_security::EnvironmentLevel::Production,
            )
        } else {
            let mut target = JvmTarget::identified(
                4321,
                JvmInstanceId::parse(&text).expect("刚生成的身份必须读得回"),
                1_700_000_000_000,
                501,
                "order-service",
                jpa_security::EnvironmentLevel::Production,
            );
            target.instance_id = None;
            target
        }
    }

    fn request(instance_text: &str) -> TraceTaskRequest {
        TraceTaskRequest::new(
            instance_text,
            MethodSelectorDto {
                class_name: "com.example.OrderService".to_string(),
                method_name: Some("createOrder".to_string()),
                descriptor: Some("(Lcom/example/Order;)V".to_string()),
            },
            vec![MethodEventKind::Entry, MethodEventKind::Exit],
            SamplingDto {
                strategy: "RATE_LIMITED".to_string(),
                max_events_per_sec: Some(50),
                every_n: None,
            },
            60,
        )
    }

    fn plan() -> DiagnosticPlan {
        let mut plan = DiagnosticPlan::new("追踪 createOrder 的调用耗时");
        plan.duration_ms = Some(60_000);
        plan.budget.max_artifact_bytes = Some(64 * 1024 * 1024);
        plan.stop_conditions = StopConditions::default();
        // 影响档走生产同一条推导链，不在用例里手拼一个 `TargetImpact`：
        // 手拼会绕过 `estimate_impact` 的分档规则，用例就会与真机不同源。
        plan.risk_assessment = Some(crate::planning::estimate_impact(
            &crate::planning::TraceSizing {
                methods: 1,
                duration_secs: 60,
                max_events_per_sec: 50,
            },
            jpa_domain::capability::SupportGrade::Supported,
        ));
        plan
    }

    fn subject() -> Subject {
        Subject::human("admin")
    }

    fn granted() -> Vec<TracePermission> {
        TracePermission::ALL
            .into_iter()
            .filter(|permission| permission.is_grantable())
            .collect()
    }

    /// 一条全过的闸门结论（闸门本身的判定由 `policy::security` 的用例负责）。
    fn admitted_gate() -> GateReport {
        GateReport {
            verdicts: crate::policy::GATE_ORDER
                .iter()
                .copied()
                .map(crate::policy::ElementVerdict::passed)
                .collect(),
            audit: AuditRef {
                event_ref: Some("audit-event".to_string()),
                decision_ref: Some("decision-event".to_string()),
            },
            authorization: AuthorizationRef {
                token_ref: Some("token".to_string()),
                approval_ref: Some("approval".to_string()),
                policy_version: Some("v1".to_string()),
            },
            sequence: Some(7),
        }
    }

    fn refused_gate() -> GateReport {
        let mut report = admitted_gate();
        report.verdicts = crate::policy::GATE_ORDER
            .iter()
            .copied()
            .map(|element| {
                if element == SafetyElement::ResourceBudget {
                    ElementVerdict::refused(
                        element,
                        &JpaError::invalid_input("事件速率超出全局上界"),
                    )
                } else {
                    ElementVerdict::passed(element)
                }
            })
            .collect();
        report
    }

    fn manager() -> TaskManager {
        let repository = std::sync::Arc::new(InMemoryTaskRepository::new());
        let host = std::sync::Arc::new(WorkerHost::new(1, 4, 2));
        TaskManager::new(
            repository,
            std::sync::Arc::new(jpa_contracts::NullProgressSink),
            host,
            ResourceBudget::new(
                ResourceQuota {
                    cpu_units: 4,
                    // 额度要盖得住一份真实申请：`ResourceRequest::minimal()` 就要 64 MiB，
                    // 计到 4 KiB 会让每条创建在调度侧被弹回，本层的闸门用例一条也跑不到。
                    memory_bytes: 256 * 1024 * 1024,
                    io_weight: 1,
                    disk_bytes: 256 * 1024 * 1024,
                },
                ResourceQuota::zero(),
            ),
            FairnessPolicy::default(),
        )
    }

    fn create(
        manager: &TaskManager,
        gate: &GateReport,
        ledger: &mut IdempotencyLedger,
        request: &TraceTaskRequest,
        target: &JvmTarget,
        plan: &DiagnosticPlan,
        granted: &[TracePermission],
    ) -> Result<TaskReceipt, ApiRejection> {
        let subject = subject();
        let context = CallContext {
            target,
            plan,
            granted,
            subject: &subject,
            workspace: WorkspaceId::new(),
            now_millis: 1_700_000_000_000,
        };
        create_task(manager, gate, ledger, request, &context)
    }

    #[test]
    fn the_eight_constraints_are_named_and_each_one_is_reachable() {
        assert_eq!(API_CONSTRAINTS.len(), 8, "§20.5 恰八条");
        assert_eq!(
            API_CONSTRAINTS,
            [
                "TARGET_IDENTITY_VALIDATION",
                "TASK_STATE_VALIDATION",
                "PERMISSION_VALIDATION",
                "TIME_RANGE_LIMIT",
                "RESPONSE_SIZE_LIMIT",
                "PAGINATION",
                "AUDIT_RECORDING",
                "IDEMPOTENCY"
            ]
        );
        // 每条约束都能被造出来：拿不到的那条等于注释。
        let target = target(true);
        let plan = plan();
        let manager = manager();
        let text = target.instance_id.as_ref().expect("已识别目标").to_string();
        let mut ledger = IdempotencyLedger::new();
        let mut granted = granted();
        let refused = refused_gate();

        // 1 目标身份
        let wrong = request("00000000-0000-0000-0000-000000000000");
        assert_eq!(
            create(
                &manager,
                &admitted_gate(),
                &mut ledger,
                &wrong,
                &target,
                &plan,
                &granted
            )
            .expect_err("身份不符必须拒")
            .constraint,
            "TARGET_IDENTITY_VALIDATION"
        );
        // 2 权限
        granted.retain(|permission| *permission != TracePermission::Install);
        assert_eq!(
            create(
                &manager,
                &admitted_gate(),
                &mut ledger,
                &request(&text),
                &target,
                &plan,
                &granted
            )
            .expect_err("缺 METHOD_TRACE_INSTALL 必须拒")
            .constraint,
            "PERMISSION_VALIDATION"
        );
        granted.push(TracePermission::Install);
        // 3 时间范围
        let mut zeroed = request(&text);
        zeroed.duration = 0;
        assert_eq!(
            create(
                &manager,
                &admitted_gate(),
                &mut ledger,
                &zeroed,
                &target,
                &plan,
                &granted
            )
            .expect_err("时长 0 必须拒")
            .constraint,
            "TIME_RANGE_LIMIT"
        );
        // 4 任务状态（闸门判红）：约束标签取自被拒的要素，而不是笼统归一条
        assert_eq!(
            create(
                &manager,
                &refused,
                &mut ledger,
                &request(&text),
                &target,
                &plan,
                &granted
            )
            .expect_err("闸门判红必须拒")
            .constraint,
            "RESPONSE_SIZE_LIMIT"
        );
        // 5 审计落点缺失
        let mut unaudited = admitted_gate();
        unaudited.audit = AuditRef::none();
        assert_eq!(
            create(
                &manager,
                &unaudited,
                &mut ledger,
                &request(&text),
                &target,
                &plan,
                &granted
            )
            .expect_err("没有审计落点的放行必须拒")
            .constraint,
            "AUDIT_RECORDING"
        );
        // 6 幂等：两次同键只提交一次
        let first = create(
            &manager,
            &admitted_gate(),
            &mut ledger,
            &request(&text),
            &target,
            &plan,
            &granted,
        )
        .expect("首次创建");
        let second = create(
            &manager,
            &admitted_gate(),
            &mut ledger,
            &request(&text),
            &target,
            &plan,
            &granted,
        )
        .expect("重放");
        assert!(!first.replayed && second.replayed);
        assert_eq!(first.task_id, second.task_id);
        assert_eq!(ledger.len(), 1);
        // 7/8 分页与返回量由 `Page` 负责（event_api 的用例钉住），此处钉标签齐备
        assert!(
            API_CONSTRAINTS.contains(&"PAGINATION")
                && API_CONSTRAINTS.contains(&"RESPONSE_SIZE_LIMIT")
        );
    }

    #[test]
    fn an_unidentified_target_cannot_be_bound_to_a_task() {
        let unresolved = target(false);
        let plan = plan();
        let manager = manager();
        let text = "11111111-1111-1111-1111-111111111111".to_string();
        let mut ledger = IdempotencyLedger::new();
        let error = create(
            &manager,
            &admitted_gate(),
            &mut ledger,
            &request(&text),
            &unresolved,
            &plan,
            &granted(),
        )
        .expect_err("目标没认出实例身份时不得建任务");
        assert_eq!(error.constraint, "TARGET_IDENTITY_VALIDATION");
        assert!(
            error.message().contains("无从校验"),
            "拒绝理由要说清是「比不了」而不是「不一样」：{}",
            error.message()
        );
    }

    #[test]
    fn sampling_without_a_ceiling_is_unspecified_rather_than_unbounded() {
        let without_rate = SamplingDto {
            strategy: "RATE_LIMITED".to_string(),
            max_events_per_sec: None,
            every_n: None,
        };
        assert_eq!(
            without_rate.to_strategy(),
            crate::probe::SamplingStrategy::Unspecified,
            "说了限流却没给数，读成「不限」就是把拒绝变成放行"
        );
        let zero_sample = SamplingDto {
            strategy: "COUNT_SAMPLED".to_string(),
            max_events_per_sec: None,
            every_n: Some(0),
        };
        assert!(
            !zero_sample.to_strategy().is_bounded(),
            "every_n = 0 不是每 0 次采一条"
        );
        assert_eq!(
            SamplingDto {
                strategy: "METHOD_TRACE_UNKNOWN".to_string(),
                max_events_per_sec: Some(1),
                every_n: None,
            }
            .to_strategy(),
            crate::probe::SamplingStrategy::Unspecified
        );
        assert_eq!(
            SamplingDto::SPEC_TAGS,
            ["ALL", "RATE_LIMITED", "COUNT_SAMPLED"]
        );
    }

    #[test]
    fn the_derived_key_is_stable_under_event_order_but_not_under_content() {
        let mut first = request("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa");
        first.events = vec![MethodEventKind::Exit, MethodEventKind::Entry];
        let mut second = request("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa");
        second.events = vec![MethodEventKind::Entry, MethodEventKind::Exit];
        assert_eq!(
            derive_idempotency_key(&first),
            derive_idempotency_key(&second),
            "只是数组顺序不同就是两个键，等于允许同一次意图装两份探针"
        );
        let mut third = request("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa");
        third.events = vec![MethodEventKind::Entry];
        assert_ne!(
            derive_idempotency_key(&first),
            derive_idempotency_key(&third)
        );
        // 显式键优先，空串键按没给处理。
        let mut explicit = first.clone();
        explicit.idempotency_key = Some("client-key-1".to_string());
        assert_eq!(explicit.idempotency_key(), "client-key-1");
        let mut blank = first.clone();
        blank.idempotency_key = Some("   ".to_string());
        assert_eq!(blank.idempotency_key(), derive_idempotency_key(&first));
    }

    #[test]
    fn the_definition_carries_the_plan_numbers_and_the_bound_instance() {
        let target = target(true);
        let plan = plan();
        let text = target.instance_id.as_ref().expect("已识别目标").to_string();
        let definition = task_definition_for(&request(&text), &plan, &target).expect("可绑定目标");
        assert_eq!(definition.task_type, TaskType::Diagnostic);
        assert_eq!(definition.jvm_instance_id, target.instance_id);
        assert_eq!(
            definition.timeout,
            Some(jpa_kernel::Duration::from_secs(60).expect("60 s 必可表示")),
            "时长三处必须同源"
        );
        assert_eq!(definition.overall_deadline, definition.timeout);
        assert_eq!(
            definition.resource_request.disk_bytes,
            plan.budget.max_artifact_bytes.expect("计划给了产物上界"),
            "产物上界没接进调度申请，磁盘就会按 minimal 的默认值放行"
        );
        definition.validate().expect("定义自洽");
        assert!(TaskType::Diagnostic.touches_live_jvm());
        assert_eq!(TaskPriority::P1Interactive, definition.priority);
    }

    #[test]
    fn the_view_reports_both_states_and_their_agreement() {
        let target = target(true);
        let plan = plan();
        let text = target.instance_id.as_ref().expect("已识别目标").to_string();
        let manager = manager();
        let mut ledger = IdempotencyLedger::new();
        let receipt = create(
            &manager,
            &admitted_gate(),
            &mut ledger,
            &request(&text),
            &target,
            &plan,
            &granted(),
        )
        .expect("创建成功");
        let record = manager.status(receipt.task_id).expect("任务在册");
        let view = task_view(&record, &receipt.task).expect("两态可映射");
        assert_eq!(view.schema_version, API_SCHEMA_VERSION);
        assert!(view.states_agree, "视图里两态必须同源：{view:?}");
        assert_eq!(view.scheduler_state, task_state_label(record.state));
        // `submit` 把任务交给唯一调度器后落在 QUEUED（本轮无 worker 可跑），而
        // `phase.rs` 的表把 QUEUED 映为 WAITING_AUTHORIZATION。视图必须说调度器
        // 实际到了哪一步，而不是 API 期望它到哪一步。
        assert_eq!(view.phase, DiagnosticPhase::WaitingAuthorization.label());
        assert!(view.audited, "闸门落过审计，视图必须说得出已审计");
        assert_eq!(view.result_count, 0, "刚建好的任务没有结果引用");
        assert_eq!(view.cancel_route, None, "没取消就没有用户口径");
        assert_eq!(
            manager.list(&TaskFilter::active()).expect("清单").len(),
            1,
            "本层不得绕过唯一调度器另建一份任务"
        );
    }

    #[test]
    fn an_unmappable_scheduler_state_is_refused_rather_than_guessed() {
        let target = target(true);
        let plan = plan();
        let text = target.instance_id.as_ref().expect("已识别目标").to_string();
        let manager = manager();
        let mut ledger = IdempotencyLedger::new();
        let receipt = create(
            &manager,
            &admitted_gate(),
            &mut ledger,
            &request(&text),
            &target,
            &plan,
            &granted(),
        )
        .expect("创建成功");
        let mut record = manager.status(receipt.task_id).expect("任务在册");
        record.state = TaskState::Interrupted;
        let error = task_view(&record, &receipt.task).expect_err("INTERRUPTED 反查不到业务态");
        assert!(
            error.summary().contains("反查业务态失败"),
            "拒绝要说清是映射断链：{}",
            error.summary()
        );
    }

    #[test]
    fn the_five_recovery_paths_each_land_on_a_known_cancel_reason() {
        let reasons = [
            RecoveryTrigger::ReplayedSubmit {
                key: "k".to_string(),
            }
            .cancel_reason(),
            RecoveryTrigger::UserCancel.cancel_reason(),
            RecoveryTrigger::Disconnect.cancel_reason(),
            RecoveryTrigger::TargetExit.cancel_reason(),
            RecoveryTrigger::DiskShort {
                path: PathBuf::from("/tmp"),
                needed_bytes: 1,
                watermark_bytes: 0,
            }
            .cancel_reason(),
        ];
        assert_eq!(reasons[0], None, "重放不是取消");
        assert_eq!(
            reasons[1..],
            [
                Some(CancelReason::UserRequested),
                Some(CancelReason::CollectorFault),
                Some(CancelReason::IdentityChanged),
                Some(CancelReason::BudgetExceeded)
            ],
            "四条取消路径各占一因，不得两条挤在同一档"
        );
        for reason in reasons[1..].iter().flatten() {
            assert_ne!(*reason, CancelReason::Unknown, "恢复路径不得把原因丢掉");
        }
        let labels = [
            RecoveryTrigger::ReplayedSubmit {
                key: "k".to_string(),
            }
            .label(),
            RecoveryTrigger::UserCancel.label(),
            RecoveryTrigger::Disconnect.label(),
            RecoveryTrigger::TargetExit.label(),
            RecoveryTrigger::DiskShort {
                path: PathBuf::from("/tmp"),
                needed_bytes: 1,
                watermark_bytes: 0,
            }
            .label(),
        ];
        let mut sorted: Vec<&'static str> = labels.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), 5, "五条路径五种标签");
    }

    #[test]
    fn a_replayed_submit_does_not_create_a_second_task() {
        let target = target(true);
        let plan = plan();
        let text = target.instance_id.as_ref().expect("已识别目标").to_string();
        let manager = manager();
        let mut ledger = IdempotencyLedger::new();
        let first = create(
            &manager,
            &admitted_gate(),
            &mut ledger,
            &request(&text),
            &target,
            &plan,
            &granted(),
        )
        .expect("首次");
        let lifecycle = ProbeLifecycle::new();
        let outcome = handle_recovery(
            &manager,
            &lifecycle,
            first.task_id,
            &RecoveryTrigger::ReplayedSubmit {
                key: request(&text).idempotency_key(),
            },
            1_700_000_001_000,
        )
        .expect("重放路径不判磁盘");
        assert_eq!(outcome.path, "IDEMPOTENT_REPLAY");
        assert!(!outcome.unilateral && !outcome.partial);
        assert_eq!(outcome.cancel_reason, None);
        assert_eq!(outcome.residual_probes, 0);
        assert_eq!(
            manager.list(&TaskFilter::active()).expect("清单").len(),
            1,
            "重放不得产生第二个任务"
        );
    }

    /// 排队中的取消：出队即终结，因此不得报「等执行体让出」的缺口。
    ///
    /// 用例名先前写的是「running / cancelling not cancelled」，而本层夹具不派发
    /// 任务，走的其实是 `CancelEffect::Dequeued`——名字与断言不符会让后来人以为
    /// CANCELLING 分支在这里被验过。运行中那一支的实证住在
    /// `crates/diagnostics/tests/safety_experiments.rs::exp3_…`（偏差 D-203）。
    #[test]
    fn a_user_cancel_while_queued_dequeues_and_reports_no_executor_gap() {
        let target = target(true);
        let plan = plan();
        let text = target.instance_id.as_ref().expect("已识别目标").to_string();
        let manager = manager();
        let mut ledger = IdempotencyLedger::new();
        let receipt = create(
            &manager,
            &admitted_gate(),
            &mut ledger,
            &request(&text),
            &target,
            &plan,
            &granted(),
        )
        .expect("创建成功");
        // 排队中的任务取消即出队（唯一调度器给出的效果，本层不猜）。
        let lifecycle = ProbeLifecycle::new();
        let outcome = handle_recovery(
            &manager,
            &lifecycle,
            receipt.task_id,
            &RecoveryTrigger::UserCancel,
            1_700_000_002_000,
        )
        .expect("取消路径");
        assert_eq!(
            outcome.cancel_reason,
            Some(CancelReason::UserRequested.label())
        );
        assert!(!outcome.unilateral, "用户取消不是系统单方停的");
        assert_eq!(
            outcome.cancel_effect,
            Some("CANCELLED_IN_QUEUE"),
            "未派发即出队，效果标签必须是排队终结而不是 CANCELLING"
        );
        assert!(
            !outcome.partial,
            "未派发即出队，没有「等执行体让出」的缺口：{}",
            outcome.disclosure
        );
        assert_eq!(outcome.state, task_state_label(TaskState::Cancelled));
    }

    #[test]
    fn disconnect_and_target_exit_are_unilateral_and_must_be_disclosed() {
        let target = target(true);
        let plan = plan();
        let text = target.instance_id.as_ref().expect("已识别目标").to_string();
        let manager = manager();
        let mut ledger = IdempotencyLedger::new();
        let receipt = create(
            &manager,
            &admitted_gate(),
            &mut ledger,
            &request(&text),
            &target,
            &plan,
            &granted(),
        )
        .expect("创建成功");
        let lifecycle = ProbeLifecycle::new();
        for trigger in [RecoveryTrigger::Disconnect, RecoveryTrigger::TargetExit] {
            let outcome = handle_recovery(
                &manager,
                &lifecycle,
                receipt.task_id,
                &trigger,
                1_700_000_003_000,
            )
            .expect("两条断链路径都可恢复");
            assert!(outcome.unilateral, "{trigger:?} 属非人为中断");
            assert!(
                !outcome.disclosure.is_empty(),
                "{trigger:?} 必须给出人读披露"
            );
        }
    }

    #[test]
    fn disk_shortfall_is_measured_not_asserted() {
        let dir = tempfile::tempdir().expect("临时目录");
        let target = target(true);
        let plan = plan();
        let text = target.instance_id.as_ref().expect("已识别目标").to_string();
        let manager = manager();
        let mut ledger = IdempotencyLedger::new();
        let receipt = create(
            &manager,
            &admitted_gate(),
            &mut ledger,
            &request(&text),
            &target,
            &plan,
            &granted(),
        )
        .expect("创建成功");
        let lifecycle = ProbeLifecycle::new();
        // 水位为 0：真实余量必然容得下 1 字节，任务继续而不是被取消。
        let ok = handle_recovery(
            &manager,
            &lifecycle,
            receipt.task_id,
            &RecoveryTrigger::DiskShort {
                path: dir.path().to_path_buf(),
                needed_bytes: 1,
                watermark_bytes: 0,
            },
            1_700_000_004_000,
        )
        .expect("磁盘判定");
        assert_eq!(ok.cancel_reason, None, "余量充足时不得取消任务");
        assert!(ok.disclosure.contains("任务继续"));
        // 水位抬到超过可用量：写前判定即拒，不等写失败后回滚。
        let short = handle_recovery(
            &manager,
            &lifecycle,
            receipt.task_id,
            &RecoveryTrigger::DiskShort {
                path: dir.path().to_path_buf(),
                needed_bytes: u64::MAX / 2,
                watermark_bytes: u64::MAX / 2,
            },
            1_700_000_005_000,
        )
        .expect("不足路径");
        assert_eq!(
            short.cancel_reason,
            Some(CancelReason::BudgetExceeded.label())
        );
        assert!(short.unilateral, "预算截断不是用户停的");
        assert!(
            short.disclosure.contains(if short.partial {
                "残留"
            } else {
                "部分完成"
            }),
            "不足路径的披露要说明产物按部分完成处理：{}",
            short.disclosure
        );
        assert!(disk_headroom_ok(dir.path(), 1, u64::MAX).is_some());
    }

    #[test]
    fn the_phase_edge_table_is_the_only_source_for_transitions() {
        assert!(phase_edge_legal(
            DiagnosticPhase::Created,
            DiagnosticPhase::Validating
        ));
        assert!(
            !phase_edge_legal(DiagnosticPhase::Created, DiagnosticPhase::Succeeded),
            "跳过校验直接成功不在边表里"
        );
        assert_eq!(PHASE_EDGES.len(), 16, "§7.3 十六条边");
    }

    #[test]
    fn the_request_serde_shape_follows_the_spec_example() {
        let json = r#"{
            "target_jvm_instance_id": "jvm-instance-id",
            "method_selector": {
                "class_name": "com.example.OrderService",
                "method_name": "createOrder",
                "descriptor": "(Lcom/example/Order;)V"
            },
            "events": ["ENTRY", "EXIT", "EXCEPTION"],
            "sampling": { "strategy": "RATE_LIMITED" },
            "duration": 60
        }"#;
        let parsed: TraceTaskRequest = serde_json::from_str(json).expect("§20.1 示例必须读得进");
        assert_eq!(
            parsed.schema_version, None,
            "示例里没有版本号，不得凭空补一个"
        );
        assert_eq!(parsed.duration, 60);
        assert_eq!(parsed.events.len(), 3);
        assert_eq!(
            parsed.sampling.to_strategy(),
            crate::probe::SamplingStrategy::Unspecified,
            "示例只给了 RATE_LIMITED 而没给速率 → 只能落「未指定」由预算收紧"
        );
        let text = serde_json::to_string(&parsed).expect("序列化");
        let back: TraceTaskRequest = serde_json::from_str(&text).expect("反");
        assert_eq!(back, parsed);
        // 未知事件标签落 Unknown 而不是被丢掉或读成 ENTRY。
        let odd: TraceTaskRequest = serde_json::from_str(
            json.replace("ENTRY", "FUTURE_KIND")
                .replace("EXIT", "ENTRY")
                .as_str(),
        )
        .expect("未知标签不得报错");
        assert!(odd.events.contains(&MethodEventKind::Unknown));
        assert!(odd.has_unrecognized_event());
    }

    #[test]
    fn the_idempotency_ledger_keeps_the_first_task_id() {
        let mut ledger = IdempotencyLedger::new();
        assert!(ledger.is_empty());
        let first = TaskId::new();
        let second = TaskId::new();
        assert!(ledger.record("k", first));
        assert!(!ledger.record("k", second), "同键第二次登记必须失败");
        assert_eq!(ledger.get("k"), Some(first));
        assert_eq!(ledger.len(), 1);
    }

    #[test]
    fn a_replayed_submit_against_a_purged_task_is_refused() {
        let manager = manager();
        let mut ledger = IdempotencyLedger::new();
        let gone = TaskId::new();
        ledger.record("k", gone);
        let target = target(true);
        let plan = plan();
        let text = target.instance_id.as_ref().expect("已识别目标").to_string();
        let mut request = request(&text);
        request.idempotency_key = Some("k".to_string());
        let error = create(
            &manager,
            &admitted_gate(),
            &mut ledger,
            &request,
            &target,
            &plan,
            &granted(),
        )
        .expect_err("台账命中但任务已不在册，不得谎报重放成功");
        assert_eq!(error.constraint, "TASK_STATE_VALIDATION");
    }

    #[test]
    fn the_eight_elements_map_onto_api_constraints_without_inventing_a_tag() {
        for element in SafetyElement::ALL {
            let constraint = ApiRejection::constraint_for_element(element);
            assert!(
                API_CONSTRAINTS.contains(&constraint),
                "{element:?} 映射到了清单外的约束标签 {constraint}"
            );
        }
        assert_eq!(
            ApiRejection::constraint_for_element(SafetyElement::OperationAudit),
            "AUDIT_RECORDING"
        );
        assert_eq!(
            ApiRejection::constraint_for_element(SafetyElement::Timeout),
            "TIME_RANGE_LIMIT"
        );
    }

    #[test]
    fn an_unknown_event_label_is_refused_before_anything_is_installed() {
        let target = target(true);
        let plan = plan();
        let text = target.instance_id.as_ref().expect("已识别目标").to_string();
        let manager = manager();
        let mut ledger = IdempotencyLedger::new();
        let mut request = request(&text);
        request.events.push(MethodEventKind::Unknown);
        let error = create(
            &manager,
            &admitted_gate(),
            &mut ledger,
            &request,
            &target,
            &plan,
            &granted(),
        )
        .expect_err("UNKNOWN 事件标签不得被当成合法类别");
        assert_eq!(error.constraint, "PERMISSION_VALIDATION");
        assert!(ledger.is_empty(), "被拒的请求不得占住幂等键");
    }

    #[test]
    fn a_duration_that_disagrees_with_the_plan_is_two_truths() {
        let target = target(true);
        let plan = plan();
        let text = target.instance_id.as_ref().expect("已识别目标").to_string();
        let manager = manager();
        let mut ledger = IdempotencyLedger::new();
        let mut request = request(&text);
        request.duration = 120;
        let error = create(
            &manager,
            &admitted_gate(),
            &mut ledger,
            &request,
            &target,
            &plan,
            &granted(),
        )
        .expect_err("请求 120 秒而计划 60 秒");
        assert_eq!(error.constraint, "TIME_RANGE_LIMIT");
    }

    #[test]
    fn the_recovery_outcome_discloses_a_missing_reason() {
        let outcome = RecoveryOutcome {
            path: "COLLECTOR_DISCONNECT",
            cancel_reason: Some(CancelReason::Unknown.label()),
            cancel_effect: None,
            state: "RUNNING",
            unilateral: true,
            partial: true,
            residual_probes: 2,
            disclosure: String::new(),
        };
        assert!(outcome.needs_disclosure(), "原因没记录就必须披露");
    }

    #[test]
    fn the_receipt_state_agrees_with_the_business_phase() {
        let target = target(true);
        let plan = plan();
        let text = target.instance_id.as_ref().expect("已识别目标").to_string();
        let manager = manager();
        let mut ledger = IdempotencyLedger::new();
        let receipt = create(
            &manager,
            &admitted_gate(),
            &mut ledger,
            &request(&text),
            &target,
            &plan,
            &granted(),
        )
        .expect("创建成功");
        assert!(receipt.state_agrees_with_phase());
        // 投递后调度态是 QUEUED（本层不自建执行体），反查的业务态必须是
        // WAITING_AUTHORIZATION——把创建当成已开始就会谎报一个跑起来的任务。
        assert_eq!(receipt.state, TaskState::Queued, "本层只能投递，不能代跳");
        assert_eq!(receipt.phase(), DiagnosticPhase::WaitingAuthorization);
        assert_eq!(receipt.task.task_ref, Some(receipt.task_id));
        assert_eq!(receipt.task.observed_pid, Some(target.pid));
        assert!(
            receipt.task.prerequisites_met(),
            "闸门放行后授权与影响都该落定"
        );
    }

    #[test]
    fn the_task_definition_refuses_a_target_without_instance_identity() {
        let unresolved = target(false);
        let plan = plan();
        let error = task_definition_for(&request("whatever"), &plan, &unresolved)
            .expect_err("没有实例身份就建不出定义");
        assert!(error.summary().contains("必须绑定实例"));
    }
}
