//! `event::relation` —— 调用关系判定与框架过滤规则
//! （`JPA-05-002 §19.1` 的 `event/relation.rs`，正文依据 §10.3~§10.6、§18.1）。
//!
//! # 关系是判出来的，不是猜出来的
//!
//! §10.4 明写「反射调用入口和实际目标方法之间的映射必须依据真实事件或明确上下文，
//! 不能仅靠方法名推断」。[`build_relation`] 因此**只吃证据**：[`RelationBasis`] 里
//! 没有「按名字猜」这一档，任何调用方想表达「我觉得是反射」都只能落
//! [`CallRelation::UnknownRelation`]。用例
//! [`a_name_based_guess_is_not_a_reflective_call`] 就是这条禁令的反证。
//!
//! # 过滤规则必须可查可审（§10.6）
//!
//! [`FrameworkFilter::describe`] 与 [`FrameworkFilter::fingerprint`] 不是便利函数：
//! 「这次排除了哪些包」如果只存在于内存里的一个 Vec，审计就无从记录，
//! §10.6 的第二个半句就成了空话。fingerprint 进审计 detail，规则一改就能看出来。

use serde::{Deserialize, Serialize};

use jpa_domain::method::MethodIdentity;

use crate::async_context::CorrelationQuality;
use crate::event::invocation::InvocationId;

/// §10.3 的调用关系（十个词逐字 + 读不回兜底）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CallRelation {
    /// DIRECT_CALL：同线程相邻、无中间框架帧
    DirectCall,
    /// NESTED_CALL：同线程但中间存在被过滤的框架帧
    NestedCall,
    /// RECURSIVE_CALL：同一方法身份在栈上自嵌套（§8.5 保留层级）
    RecursiveCall,
    /// CALLBACK：被调方在提交时刻未知，由回调注册决定
    Callback,
    /// REFLECTIVE_CALL：有真实反射点证据（§10.4，不得凭名字判）
    ReflectiveCall,
    /// NATIVE_BOUNDARY：跨越 native 帧，Java 侧栈不完整
    NativeBoundary,
    /// ASYNC_SUBMISSION：提交侧的一次异步投递（§11.4）
    AsyncSubmission,
    /// ASYNC_EXECUTION：执行侧接续同一次异步任务
    AsyncExecution,
    /// CONTINUATION：同一逻辑控制的续跑（虚拟线程挂载/协程恢复）
    Continuation,
    /// UNKNOWN_RELATION：关系成立但类型判不出
    UnknownRelation,
    /// 读不回：不得冒充上面十种之一
    #[default]
    #[serde(other)]
    Unrecognized,
}

impl CallRelation {
    /// §10.3 的十种关系（不含兜底）。
    pub const SPEC_TAGS: [&'static str; 10] = [
        "DIRECT_CALL",
        "NESTED_CALL",
        "RECURSIVE_CALL",
        "CALLBACK",
        "REFLECTIVE_CALL",
        "NATIVE_BOUNDARY",
        "ASYNC_SUBMISSION",
        "ASYNC_EXECUTION",
        "CONTINUATION",
        "UNKNOWN_RELATION",
    ];

    /// 全 list（11 值）。
    pub const ALL: [CallRelation; 11] = [
        CallRelation::DirectCall,
        CallRelation::NestedCall,
        CallRelation::RecursiveCall,
        CallRelation::Callback,
        CallRelation::ReflectiveCall,
        CallRelation::NativeBoundary,
        CallRelation::AsyncSubmission,
        CallRelation::AsyncExecution,
        CallRelation::Continuation,
        CallRelation::UnknownRelation,
        CallRelation::Unrecognized,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            CallRelation::DirectCall => "DIRECT_CALL",
            CallRelation::NestedCall => "NESTED_CALL",
            CallRelation::RecursiveCall => "RECURSIVE_CALL",
            CallRelation::Callback => "CALLBACK",
            CallRelation::ReflectiveCall => "REFLECTIVE_CALL",
            CallRelation::NativeBoundary => "NATIVE_BOUNDARY",
            CallRelation::AsyncSubmission => "ASYNC_SUBMISSION",
            CallRelation::AsyncExecution => "ASYNC_EXECUTION",
            CallRelation::Continuation => "CONTINUATION",
            CallRelation::UnknownRelation => "UNKNOWN_RELATION",
            CallRelation::Unrecognized => "UNRECOGNIZED",
        }
    }

    /// 反查标签。
    pub fn parse(text: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|relation| relation.label() == text)
            .unwrap_or(CallRelation::Unrecognized)
    }

    /// 是否属于同一线程内的同步关系（§10.1 走线程级调用栈）。
    #[must_use]
    pub const fn is_synchronous(self) -> bool {
        matches!(
            self,
            CallRelation::DirectCall
                | CallRelation::NestedCall
                | CallRelation::RecursiveCall
                | CallRelation::Callback
                | CallRelation::ReflectiveCall
                | CallRelation::NativeBoundary
        )
    }

    /// 是否需要异步上下文才能成立（§11.1）。
    #[must_use]
    pub const fn requires_async_context(self) -> bool {
        matches!(
            self,
            CallRelation::AsyncSubmission
                | CallRelation::AsyncExecution
                | CallRelation::Continuation
        )
    }

    /// 该关系能否作为事实呈现（§21.4 末句）。
    ///
    /// `UnknownRelation` 与兜底都不算事实：它们只是「知道有这层关系、但说不清是什么」，
    /// 调用树里必须按推断呈现。
    #[must_use]
    pub const fn is_assertable(self) -> bool {
        !matches!(
            self,
            CallRelation::UnknownRelation | CallRelation::Unrecognized
        )
    }
}

/// §10.3 十个词的清单（守护用例与追溯矩阵引用，不在多处写死）。
pub const RELATION_TAGS: [&str; 10] = CallRelation::SPEC_TAGS;

/// 关系判定的依据类型。
///
/// 五个正式值各对应一条规范出处，`GuessedFromName` 是**唯一被明令禁止**的一档：
/// 它必须存在于枚举里，否则「不得仅靠方法名推断」就只能靠注释表达，
/// 而注释不会让任何一次调用失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationBasis {
    /// 线程级调用栈相邻（§10.1）
    ThreadInvocationStack,
    /// 显式上下文传递（§12.3 第 2 级）
    ExplicitContext,
    /// 异步上下文记录（§11.3）
    AsyncContextLink,
    /// 运行时方法事件本身（§10.4 的「依据真实事件」）
    RuntimeEvent,
    /// 跨 native 边界（§10.3 的 NATIVE_BOUNDARY）
    NativeFrame,
    /// 仅凭名字推断（§10.4 明令禁止，永不产出正式关系）
    GuessedFromName,
}

/// 异步关系的相位（§11.4：提交与执行必须区分）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AsyncPhase {
    /// 提交侧：任务已投递，尚未开始
    Submission,
    /// 执行侧：已从异步上下文接续
    Execution,
}

/// 一次关系判定的全部输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationEvidence {
    /// 依据类型
    pub basis: RelationBasis,
    /// 父子是否同一方法身份（含 ClassLoader 与 descriptor）
    pub same_method: bool,
    /// 中间是否存在被过滤掉的框架帧（§10.6）
    pub framework_frames_between: bool,
    /// 是否观测到反射调用点（§10.4：必须是事件级证据）
    pub reflective_site: bool,
    /// 是否跨越 native 帧
    pub crosses_native: bool,
    /// 异步侧的上下文标识（`Some` 表示这次关系由异步链路接续）
    pub async_context_id: Option<u64>,
    /// 异步相位（§11.4）；`None` = 本次判定不是异步关系
    pub async_phase: Option<AsyncPhase>,
    /// 是否为续跑（虚拟线程重挂载、协程恢复）
    pub is_continuation: bool,
}

impl RelationEvidence {
    /// 同线程栈上的一次父子观测（最常见的形态）。
    #[must_use]
    pub fn on_thread_stack(same_method: bool, framework_between: bool) -> Self {
        Self {
            basis: RelationBasis::ThreadInvocationStack,
            same_method,
            framework_frames_between: framework_between,
            reflective_site: false,
            crosses_native: false,
            async_context_id: None,
            async_phase: None,
            is_continuation: false,
        }
    }
}

/// §10.3 / §10.4 的判定表。
#[must_use]
pub fn build_relation(evidence: &RelationEvidence) -> CallRelation {
    if evidence.basis == RelationBasis::GuessedFromName {
        // §10.4 的硬禁令：名字推断不产生任何正式关系。
        return CallRelation::UnknownRelation;
    }
    let is_async = evidence.async_context_id.is_some()
        || evidence.async_phase.is_some()
        || evidence.basis == RelationBasis::AsyncContextLink;
    if is_async {
        if evidence.is_continuation {
            return CallRelation::Continuation;
        }
        return match evidence.async_phase {
            Some(AsyncPhase::Submission) => CallRelation::AsyncSubmission,
            Some(AsyncPhase::Execution) => CallRelation::AsyncExecution,
            // 没说相位时只能从证据推：拿到了异步上下文 id 就是执行侧，
            // 否则是提交侧（投递动作已被观测、但还没接到执行侧的观测）。
            None if evidence.basis == RelationBasis::AsyncContextLink => {
                CallRelation::AsyncExecution
            }
            None => CallRelation::AsyncSubmission,
        };
    }
    if evidence.crosses_native || evidence.basis == RelationBasis::NativeFrame {
        return CallRelation::NativeBoundary;
    }
    // 反射：只认事件级证据（§10.4「依据真实事件或明确上下文」）。
    if evidence.reflective_site
        && matches!(
            evidence.basis,
            RelationBasis::RuntimeEvent | RelationBasis::ThreadInvocationStack
        )
    {
        return CallRelation::ReflectiveCall;
    }
    if evidence.same_method && evidence.basis == RelationBasis::ThreadInvocationStack {
        return CallRelation::RecursiveCall;
    }
    match evidence.basis {
        RelationBasis::ThreadInvocationStack => {
            if evidence.framework_frames_between {
                CallRelation::NestedCall
            } else {
                CallRelation::DirectCall
            }
        }
        RelationBasis::ExplicitContext => CallRelation::Callback,
        RelationBasis::RuntimeEvent => CallRelation::DirectCall,
        // 到这里已经没有可判的依据了：宁可 Unknown，也不给一个看起来合理的类型。
        _ => CallRelation::UnknownRelation,
    }
}

impl RelationBasis {
    /// 依据类型的落盘标签视图（与 [`basis_label`] 同一事实，不得两处各写一份）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        basis_label(self)
    }
}

/// §18.1 的 `InvocationRelation` 实体。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvocationRelation {
    /// 父调用
    pub parent_invocation_id: InvocationId,
    /// 子调用
    pub child_invocation_id: InvocationId,
    /// 关系类型（§10.3）
    pub relation: CallRelation,
    /// 判定依据（可回查，不是装饰）
    pub basis: &'static str,
    /// 关系可信度（§12.5 同源分档）
    pub quality: CorrelationQuality,
    /// 父方法身份（建树时不必回查事件表）
    pub parent_method: MethodIdentity,
    /// 子方法身份
    pub child_method: MethodIdentity,
}

impl InvocationRelation {
    /// 由证据建一条关系。
    #[must_use]
    pub fn build(
        parent_invocation_id: InvocationId,
        child_invocation_id: InvocationId,
        evidence: &RelationEvidence,
        parent_method: MethodIdentity,
        child_method: MethodIdentity,
    ) -> Self {
        let relation = build_relation(evidence);
        Self {
            parent_invocation_id,
            child_invocation_id,
            relation,
            basis: basis_label(evidence.basis),
            quality: quality_for(evidence, relation),
            parent_method,
            child_method,
        }
    }

    /// 是否可作为事实进入调用树（§21.2 的展示前提）。
    #[must_use]
    pub fn is_assertable(&self) -> bool {
        self.relation.is_assertable() && self.quality.is_assertable()
    }
}

/// 依据类型的落盘标签。
#[must_use]
pub const fn basis_label(basis: RelationBasis) -> &'static str {
    match basis {
        RelationBasis::ThreadInvocationStack => "THREAD_INVOCATION_STACK",
        RelationBasis::ExplicitContext => "EXPLICIT_CONTEXT",
        RelationBasis::AsyncContextLink => "ASYNC_CONTEXT_LINK",
        RelationBasis::RuntimeEvent => "RUNTIME_EVENT",
        RelationBasis::NativeFrame => "NATIVE_FRAME",
        RelationBasis::GuessedFromName => "GUESSED_FROM_NAME",
    }
}

/// 关系可信度：证据类型决定上限。
///
/// 名字推断即使最后蒙对了类型，也只能到 `Inferred`——§12.5 的 `DIRECT` 要求
/// 「直接读取到已传播的上下文」，凭方法名猜出来的关系永远不满足。
#[must_use]
pub fn quality_for(evidence: &RelationEvidence, relation: CallRelation) -> CorrelationQuality {
    if !relation.is_assertable() {
        return CorrelationQuality::Unavailable;
    }
    match evidence.basis {
        RelationBasis::ThreadInvocationStack | RelationBasis::RuntimeEvent => {
            CorrelationQuality::Direct
        }
        RelationBasis::ExplicitContext | RelationBasis::AsyncContextLink => {
            CorrelationQuality::Propagated
        }
        RelationBasis::NativeFrame => CorrelationQuality::Correlated,
        RelationBasis::GuessedFromName => CorrelationQuality::Inferred,
    }
}

/// §10.6 的过滤作用域（五类排除逐项给位）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FilterScope {
    /// JDK 内部方法
    JdkInternal,
    /// Agent Runtime 自身方法（§23.1 TC-025）
    AgentRuntime,
    /// 日志框架
    LoggingFramework,
    /// 常见代理框架内部方法
    ProxyFramework,
    /// 指定基础设施包
    InfrastructurePackage,
}

impl FilterScope {
    /// §10.6 的五类（逐字对应，一个不能少）。
    pub const ALL: [FilterScope; 5] = [
        FilterScope::JdkInternal,
        FilterScope::AgentRuntime,
        FilterScope::LoggingFramework,
        FilterScope::ProxyFramework,
        FilterScope::InfrastructurePackage,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            FilterScope::JdkInternal => "JDK_INTERNAL",
            FilterScope::AgentRuntime => "AGENT_RUNTIME",
            FilterScope::LoggingFramework => "LOGGING_FRAMEWORK",
            FilterScope::ProxyFramework => "PROXY_FRAMEWORK",
            FilterScope::InfrastructurePackage => "INFRASTRUCTURE_PACKAGE",
        }
    }

    /// 默认前缀模式（Agent Runtime 一项没有可猜的默认值，故返回 `None`）。
    #[must_use]
    pub const fn default_pattern(self) -> Option<&'static str> {
        match self {
            FilterScope::JdkInternal => Some("java/"),
            FilterScope::LoggingFramework => Some("org/slf4j/"),
            FilterScope::ProxyFramework => Some("jdk/proxy"),
            FilterScope::AgentRuntime | FilterScope::InfrastructurePackage => None,
        }
    }
}

/// 过滤动作。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FilterAction {
    /// 排除（不插桩）
    #[default]
    Exclude,
    /// 显式包含（覆盖前一条排除）
    Include,
}

impl FilterAction {
    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            FilterAction::Exclude => "EXCLUDE",
            FilterAction::Include => "INCLUDE",
        }
    }
}

/// 一条过滤规则。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterRule {
    /// 作用域
    pub scope: FilterScope,
    /// JVM 内部名前缀（`com/example/` 形式，与 `ClassIdentity::internal_name` 同构）
    pub prefix: String,
    /// 动作
    pub action: FilterAction,
    /// 规则来源说明（§10.6「可查看和审计」要求能说出这是谁定的）
    pub origin: String,
}

impl FilterRule {
    /// 按作用域建规则；作用域没有默认前缀时必须显式给。
    #[must_use]
    pub fn new(scope: FilterScope, prefix: impl Into<String>, action: FilterAction) -> Self {
        Self {
            scope,
            prefix: prefix.into(),
            action,
            origin: "operator".to_string(),
        }
    }

    /// 默认规则集：四类有默认前缀的作用域各一条排除。
    #[must_use]
    pub fn defaults() -> Vec<Self> {
        FilterScope::ALL
            .into_iter()
            .filter_map(|scope| {
                scope
                    .default_pattern()
                    .map(|pattern| Self::new(scope, pattern, FilterAction::Exclude))
            })
            .collect()
    }
}

/// §10.6 的过滤规则集合。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FrameworkFilter {
    /// 规则（顺序即优先级，后配的同前缀规则覆盖先前）
    pub rules: Vec<FilterRule>,
}

impl FrameworkFilter {
    /// 用默认规则集建一个过滤器。
    #[must_use]
    pub fn with_defaults() -> Self {
        Self {
            rules: FilterRule::defaults(),
        }
    }

    /// 是否排除该方法：命中最后一条匹配规则（后配覆盖先配）。
    #[must_use]
    pub fn excludes(&self, method: &MethodIdentity) -> bool {
        matches!(self.decide(method), FilterAction::Exclude)
    }

    /// 命中哪条动作；无命中时为 `Include`（默认全收，由选择器再按白名单收紧）。
    #[must_use]
    pub fn decide(&self, method: &MethodIdentity) -> FilterAction {
        let name = &method.class_identity.internal_name;
        self.rules
            .iter()
            .rev()
            .find(|rule| name.starts_with(rule.prefix.as_str()))
            .map(|rule| rule.action)
            .unwrap_or(FilterAction::Include)
    }

    /// 可查看：规则清单（§10.6 前半句）。
    #[must_use]
    pub fn describe(&self) -> Vec<String> {
        self.rules
            .iter()
            .map(|rule| {
                format!(
                    "{} {} {} ({})",
                    rule.scope.label(),
                    rule.action.label(),
                    rule.prefix,
                    rule.origin
                )
            })
            .collect()
    }

    /// 可审计：规则指纹（进审计 detail，规则一变审计就能看出来）。
    #[must_use]
    pub fn fingerprint(&self) -> String {
        let mut digest: u64 = 0xcbf2_9ce4_8422_2325;
        for rule in &self.rules {
            for byte in rule
                .scope
                .label()
                .as_bytes()
                .iter()
                .chain(rule.action.label().as_bytes())
                .chain(rule.prefix.as_bytes())
            {
                digest ^= u64::from(*byte);
                digest = digest.wrapping_mul(0x100_0000_01b3);
            }
        }
        format!("filter-{:016x}", digest)
    }
}

/// 便捷入口：过滤器是否放行该方法（§10.6 的「排除」语义）。
#[must_use]
pub fn matches_filter(method: &MethodIdentity, filter: &FrameworkFilter) -> FilterAction {
    filter.decide(method)
}

/// §10.5 的代理去重键。
///
/// 三段缺一不可：
///
/// - 父调用：不同业务调用打到同一个代理方法上是两次，不能合；
/// - 目标方法身份：代理类、`InvocationHandler`、目标方法、框架内部调用四个插桩点
///   必须能区分开（§10.5 列的正是这四项）；
/// - **进入序号**：没有它，同一个父调用里对同一方法的两次真实调用就会被
///   合并成一次——那是与「重复计数」同样严重的错。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProxyDedupKey {
    /// 发起调用的那一次调用
    pub parent_invocation_id: InvocationId,
    /// 被调方法身份
    pub target: MethodIdentity,
    /// 该父调用内的进入序号（agent 侧每线程计数器给出）
    pub entry_ordinal: u64,
}

/// 是否是一次重复观测。返回 `true` 表示**已经见过**，调用方必须丢弃而不是再计一次。
///
/// 丢弃动作本身要计入 `dropped`：§10.5 要防的是「一个业务调用被重复计数」，
/// 如果去重后不留痕，下游就无法知道这条关系是被代理层级折叠过的。
#[must_use]
pub fn is_duplicate_proxy_observation(
    seen: &mut std::collections::HashSet<ProxyDedupKey>,
    key: &ProxyDedupKey,
) -> bool {
    !seen.insert(key.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::class::ClassIdentity;
    use jpa_kernel::JvmInstanceId;

    #[test]
    fn include_action_round_trips() {
        let action: FilterAction = serde_json::from_str("\"INCLUDE\"").expect("动作可读回");
        assert_eq!(action, FilterAction::Include);
    }

    fn instance() -> JvmInstanceId {
        JvmInstanceId::parse("01a241da-44cf-71d8-a355-1ee70e81f7db").expect("固定 UUID")
    }

    fn method(internal: &str, name: &str, descriptor: &str) -> MethodIdentity {
        MethodIdentity {
            class_identity: ClassIdentity {
                jvm_instance_id: instance(),
                class_loader_id: None,
                internal_name: internal.to_string(),
                definition_version: Some(1),
            },
            name: name.to_string(),
            descriptor: Some(descriptor.to_string()),
        }
    }

    #[test]
    fn ten_relations_are_named_verbatim() {
        let tags: Vec<&str> = CallRelation::ALL
            .iter()
            .copied()
            .filter(|relation| *relation != CallRelation::Unrecognized)
            .map(CallRelation::label)
            .collect();
        assert_eq!(tags, RELATION_TAGS.to_vec());
        assert_eq!(RELATION_TAGS.len(), 10, "§10.3 十种关系一个不能少");
    }

    #[test]
    fn adjacent_same_thread_calls_are_direct() {
        let relation = build_relation(&RelationEvidence::on_thread_stack(false, false));
        assert_eq!(relation, CallRelation::DirectCall);
        assert!(relation.is_synchronous());
    }

    #[test]
    fn a_filtered_framework_frame_in_between_makes_it_nested() {
        // §10.6 过滤掉代理/日志帧之后，父子关系仍在但不是直接调用。
        let relation = build_relation(&RelationEvidence::on_thread_stack(false, true));
        assert_eq!(relation, CallRelation::NestedCall);
    }

    #[test]
    fn recursion_is_detected_by_identity_not_by_name() {
        // §8.5 + §7.2：同身份才算递归；descriptor 不同就是两个方法。
        let same = method("com/example/Fib", "fib", "(I)I");
        let other = method("com/example/Fib", "fib", "(J)I");
        let evidence = RelationEvidence {
            same_method: same == other,
            ..RelationEvidence::on_thread_stack(same == other, false)
        };
        assert_eq!(
            build_relation(&evidence),
            CallRelation::DirectCall,
            "不同 descriptor 不是递归"
        );
        let recursive = RelationEvidence::on_thread_stack(true, false);
        assert_eq!(build_relation(&recursive), CallRelation::RecursiveCall);
    }

    #[test]
    fn a_name_based_guess_is_not_a_reflective_call() {
        // §10.4 的反证：只有名字推断时不得产出 REFLECTIVE_CALL。
        let guessed = RelationEvidence {
            basis: RelationBasis::GuessedFromName,
            same_method: false,
            framework_frames_between: false,
            reflective_site: true,
            crosses_native: false,
            async_context_id: None,
            async_phase: None,
            is_continuation: false,
        };
        assert_eq!(build_relation(&guessed), CallRelation::UnknownRelation);
        assert!(!build_relation(&guessed).is_assertable());
        assert_eq!(
            quality_for(&guessed, CallRelation::ReflectiveCall),
            CorrelationQuality::Inferred,
            "即便蒙对类型，可信度也只能到推断"
        );
    }

    #[test]
    fn a_runtime_event_evidence_does_yield_a_reflective_call() {
        let evidence = RelationEvidence {
            basis: RelationBasis::RuntimeEvent,
            same_method: false,
            framework_frames_between: false,
            reflective_site: true,
            crosses_native: false,
            async_context_id: None,
            async_phase: None,
            is_continuation: false,
        };
        assert_eq!(build_relation(&evidence), CallRelation::ReflectiveCall);
        assert_eq!(
            quality_for(&evidence, CallRelation::ReflectiveCall),
            CorrelationQuality::Direct,
            "§10.4 的真实事件证据足以成 DIRECT"
        );
    }

    #[test]
    fn async_submission_and_execution_are_distinguishable() {
        // §11.4：提交与执行是两个关系，不能合成一条。
        let submission = RelationEvidence {
            basis: RelationBasis::ExplicitContext,
            same_method: false,
            framework_frames_between: false,
            reflective_site: false,
            crosses_native: false,
            async_context_id: None,
            async_phase: Some(AsyncPhase::Submission),
            is_continuation: false,
        };
        assert_eq!(build_relation(&submission), CallRelation::AsyncSubmission);
        let execution = RelationEvidence {
            basis: RelationBasis::AsyncContextLink,
            async_context_id: Some(7),
            async_phase: Some(AsyncPhase::Execution),
            ..submission.clone()
        };
        assert_eq!(build_relation(&execution), CallRelation::AsyncExecution);
        let continuation = RelationEvidence {
            is_continuation: true,
            ..execution.clone()
        };
        assert_eq!(build_relation(&continuation), CallRelation::Continuation);
        for evidence in [submission, execution, continuation] {
            assert!(build_relation(&evidence).requires_async_context());
        }
    }

    #[test]
    fn an_explicit_context_without_an_async_phase_is_a_callback() {
        // §10.3 第四项 CALLBACK 与 ASYNC_SUBMISSION 的区分就靠相位：
        // 没有异步投递证据的显式上下文传递只能算回调。
        let callback = RelationEvidence {
            basis: RelationBasis::ExplicitContext,
            same_method: false,
            framework_frames_between: false,
            reflective_site: false,
            crosses_native: false,
            async_context_id: None,
            async_phase: None,
            is_continuation: false,
        };
        assert_eq!(build_relation(&callback), CallRelation::Callback);
        assert!(build_relation(&callback).is_synchronous());
    }

    #[test]
    fn a_native_frame_boundary_is_reported_as_such() {
        // §10.3 第六项：跨 native 后 Java 侧栈不完整，必须留下痕迹而不是当成直调。
        let evidence = RelationEvidence {
            basis: RelationBasis::NativeFrame,
            same_method: false,
            framework_frames_between: false,
            reflective_site: false,
            crosses_native: true,
            async_context_id: None,
            async_phase: None,
            is_continuation: false,
        };
        assert_eq!(build_relation(&evidence), CallRelation::NativeBoundary);
        assert_eq!(
            quality_for(&evidence, CallRelation::NativeBoundary),
            CorrelationQuality::Correlated,
            "跨 native 的父子关系不是直接读取到的上下文"
        );
    }

    #[test]
    fn a_relation_carries_its_basis_and_quality_into_the_record() {
        let parent = method("com/example/OrderService", "create", "()V");
        let child = method("com/example/PricingService", "calculate", "()V");
        let relation = InvocationRelation::build(
            InvocationId(1),
            InvocationId(2),
            &RelationEvidence::on_thread_stack(false, false),
            parent.clone(),
            child.clone(),
        );
        assert_eq!(relation.basis, "THREAD_INVOCATION_STACK");
        assert_eq!(relation.quality, CorrelationQuality::Direct);
        assert_eq!(relation.relation, CallRelation::DirectCall);
        assert!(relation.is_assertable());
        assert_eq!(relation.parent_method, parent);
        assert_eq!(relation.child_method, child);
    }

    #[test]
    fn an_unknown_relation_is_never_assertable() {
        let relation = InvocationRelation::build(
            InvocationId(1),
            InvocationId(2),
            &RelationEvidence {
                basis: RelationBasis::GuessedFromName,
                same_method: false,
                framework_frames_between: false,
                reflective_site: false,
                crosses_native: false,
                async_context_id: None,
                async_phase: None,
                is_continuation: false,
            },
            method("a/B", "b", "()V"),
            method("c/D", "d", "()V"),
        );
        assert!(
            !relation.is_assertable(),
            "§21.4：不能把不完整的关系呈现为事实"
        );
        assert_eq!(relation.quality, CorrelationQuality::Unavailable);
    }

    #[test]
    fn five_filter_categories_are_all_represented() {
        // §10.6 五类逐个点名。
        let labels: Vec<&str> = FilterScope::ALL
            .iter()
            .copied()
            .map(FilterScope::label)
            .collect();
        assert_eq!(
            labels,
            vec![
                "JDK_INTERNAL",
                "AGENT_RUNTIME",
                "LOGGING_FRAMEWORK",
                "PROXY_FRAMEWORK",
                "INFRASTRUCTURE_PACKAGE"
            ]
        );
        assert_eq!(
            FilterScope::AgentRuntime.default_pattern(),
            None,
            "agent 自身的前缀必须由运维给，不能猜"
        );
        assert_eq!(FilterScope::InfrastructurePackage.default_pattern(), None);
    }

    #[test]
    fn default_rules_exclude_jdk_and_logging() {
        let filter = FrameworkFilter::with_defaults();
        assert!(filter.excludes(&method(
            "java/util/ArrayList",
            "get",
            "(I)Ljava/lang/Object;"
        )));
        assert!(filter.excludes(&method("org/slf4j/Logger", "info", "(Ljava/lang/String;)V")));
        assert!(!filter.excludes(&method("com/example/OrderService", "create", "()V")));
        assert_eq!(
            matches_filter(
                &method("com/example/OrderService", "create", "()V"),
                &filter
            ),
            FilterAction::Include
        );
    }

    #[test]
    fn a_later_include_rule_overrides_an_earlier_exclusion() {
        let mut filter = FrameworkFilter::with_defaults();
        filter.rules.push(FilterRule::new(
            FilterScope::JdkInternal,
            "java/util/concurrent/",
            FilterAction::Include,
        ));
        assert!(
            filter.excludes(&method("java/util/Arrays", "sort", "([I)V")),
            "更窄的放行不得扩大到其他 JDK 包"
        );
        assert!(
            !filter.excludes(&method(
                "java/util/concurrent/ThreadPoolExecutor",
                "run",
                "()V"
            )),
            "后配的窄规则应覆盖先配的宽规则"
        );
    }

    #[test]
    fn the_agent_itself_is_only_filtered_when_an_explicit_rule_exists() {
        // §23.1 TC-025：Agent 自身排除。默认集里没有它，必须显式配并留下证据。
        let defaults = FrameworkFilter::with_defaults();
        assert!(!defaults.excludes(&method("com/example/agent/ProbeRuntime", "emit", "()V")));
        let mut filter = defaults.clone();
        filter.rules.push(FilterRule::new(
            FilterScope::AgentRuntime,
            "com/example/agent/",
            FilterAction::Exclude,
        ));
        assert!(filter.excludes(&method("com/example/agent/ProbeRuntime", "emit", "()V")));
        assert_ne!(
            filter.fingerprint(),
            defaults.fingerprint(),
            "规则变化必须能在审计指纹上看出来"
        );
    }

    #[test]
    fn rules_are_viewable_as_text() {
        // §10.6「必须可查看和审计」的落点。
        let filter = FrameworkFilter::with_defaults();
        let described = filter.describe();
        assert_eq!(described.len(), filter.rules.len());
        assert!(described
            .iter()
            .any(|line| line.starts_with("JDK_INTERNAL EXCLUDE java/")));
        assert!(filter.fingerprint().starts_with("filter-"));
        assert_eq!(filter.fingerprint().len(), "filter-".len() + 16);
    }

    #[test]
    fn serde_round_trip_keeps_the_relation_tags() {
        for relation in CallRelation::ALL {
            let json = serde_json::to_string(&relation).expect("序列化");
            let back: CallRelation = serde_json::from_str(&json).expect("反序列化");
            assert_eq!(back, relation, "{json} 往返");
        }
        let forward: CallRelation = serde_json::from_str("\"RPC_CALL\"").expect("向前兼容");
        assert_eq!(forward, CallRelation::Unrecognized);
    }

    #[test]
    fn a_proxy_layer_does_not_double_count_the_same_business_call() {
        // §10.5：代理类 / InvocationHandler / 目标方法 / 框架内部四个插桩点
        // 指向同一次业务调用时必须只计一次。
        let mut seen = std::collections::HashSet::new();
        let key = ProxyDedupKey {
            parent_invocation_id: InvocationId(1),
            target: method("com/example/OrderService", "create", "()V"),
            entry_ordinal: 3,
        };
        assert!(
            !is_duplicate_proxy_observation(&mut seen, &key),
            "首次观测放行"
        );
        assert!(
            is_duplicate_proxy_observation(&mut seen, &key),
            "同一插桩链的重复观测必须丢"
        );
        assert!(is_duplicate_proxy_observation(&mut seen, &key));
        assert_eq!(seen.len(), 1, "三次观测只留一条关系");
    }

    #[test]
    fn two_real_invocations_of_the_same_method_are_not_merged_by_dedup() {
        // 反证：进入序号不同就是两次调用，去重不得把它们合成一次（§8.3）。
        let mut seen = std::collections::HashSet::new();
        let base = ProxyDedupKey {
            parent_invocation_id: InvocationId(1),
            target: method("com/example/OrderService", "create", "()V"),
            entry_ordinal: 1,
        };
        let second = ProxyDedupKey {
            entry_ordinal: 2,
            ..base.clone()
        };
        assert!(!is_duplicate_proxy_observation(&mut seen, &base));
        assert!(!is_duplicate_proxy_observation(&mut seen, &second));
        assert_eq!(seen.len(), 2);
        // 另一个父调用的同一目标方法也不是重复。
        let other_parent = ProxyDedupKey {
            parent_invocation_id: InvocationId(9),
            ..base
        };
        assert!(!is_duplicate_proxy_observation(&mut seen, &other_parent));
    }
}
