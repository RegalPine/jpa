//! `planning::planner` —— 动态方法追踪的诊断计划生成（`JPA-05-002 §19.1` 的
//! `planning/planner.rs`）。
//!
//! 本文件的唯一职责：把「意图 + 选择结果 + 预算」装配成
//! [`domain::diagnostic::DiagnosticPlan`]，且 **§8.1 的十二字段一个都不许留成默认值**
//! （除了规范本身就允许 `None` 的三项）。留默认值的计划会被下游当成「有人写过但没写完」，
//! 而审计要回答的恰恰是「这一步做没做」。
//!
//! # 步骤清单是固定的，不是拼出来的
//!
//! [`step_inventory`] 是一张常量表：动态方法追踪的执行顺序由 §8.3 的检查项与
//! §17.5 的安全实验决定，让调用方自定义步骤就等于让使用者跳过「身份确认」或「撤除」。
//!  ordinal 从 1 起连续，最后两步（影响登记、审计封存）是**必需步骤**——
//! `JPA-05-001 §4.8` 要求全部操作有审计记录，可选项就会被读成「可以不做」。
//!
//! # 空选择不是错误吗？
//!
//! 是错误，而且是**特定**错误：一个都追不了（全类无 `-g`）走
//! `ErrorKind::UnsupportedVersion` + `ExitCode::CapabilityUnsupported`——
//! 这条映射直接沿用 `collector-core::bridge` 的既有口径（该文件 §注释的第 62 行
//! 就把「真正不足的是能力」归到这对上），不另立第三套。

use jpa_collector_core::budget::OnlineBudget;
use jpa_domain::capability::{CapabilityKind, SupportGrade};
use jpa_domain::diagnostic::{DiagnosticPlan, DiagnosticStep, StopConditions};
use jpa_kernel::{ErrorKind, ExitCode, JpaError};

use super::super::probe::{MethodEventKind, SamplingStrategy, SelectionReport};
use super::super::target::JvmTarget;
use super::budget::{
    budget_for, derive_sizing, estimate_impact, reconcile_with_global, require_bounded,
    require_bounded_sampling,
};
use crate::{DiagnosticError, SafetyElement, TraceError};

/// 一步：`(动作标识, 是否必需)`。
pub type StepSpec = (&'static str, bool);

/// 动态方法追踪的步骤清单（顺序即执行顺序）。
///
/// 每条动作标识都是下游可对齐的字符串（`jcmd` 子命令 / Bridge 操作名 / 探针动作），
/// 不是散文——审计与报告要能按它 grep。
pub const STEP_INVENTORY: [StepSpec; 12] = [
    ("attach", true),
    ("capability.probe", true),
    ("target.identity.confirm", true),
    ("authorization.check", true),
    ("budget.derive", true),
    ("selector.resolve", true),
    ("probe.install", true),
    ("probe.activate", true),
    ("events.collect", true),
    ("probe.stop", true),
    ("probe.remove", true),
    ("audit.seal", true),
];

/// 步骤条数（用例钉住它：加步骤必须同时加它的反证）。
pub const PLAN_STEP_COUNT: usize = STEP_INVENTORY.len();

/// 一次追踪请求（§20.1 请求体的 Rust 侧形状）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TracePlanRequest {
    /// 目标 JVM
    pub target: JvmTarget,
    /// 全限定类名（可带末尾 `*`）
    pub class_name: String,
    /// 方法名；`None` = 该类全部方法
    pub method_name: Option<String>,
    /// 描述符；`None` = 全部重载
    pub descriptor: Option<String>,
    /// 请求的事件类别（§20.1 `events`）
    pub events: Vec<MethodEventKind>,
    /// 采样策略（§20.1 `sampling`）
    pub sampling: SamplingStrategy,
    /// 追踪时长（秒，§20.1 `duration`）
    pub duration_secs: u64,
}

impl TracePlanRequest {
    /// 构造一次请求（§20.1 的六个字段一一对应）。
    #[must_use]
    pub fn new(
        target: JvmTarget,
        class_name: impl Into<String>,
        method_name: Option<String>,
        descriptor: Option<String>,
        events: Vec<MethodEventKind>,
        sampling: SamplingStrategy,
        duration_secs: u64,
    ) -> Self {
        Self {
            target,
            class_name: class_name.into(),
            method_name,
            descriptor,
            events,
            sampling,
            duration_secs,
        }
    }

    /// 是否按生产环境对待。
    #[must_use]
    pub fn is_production(&self) -> bool {
        self.target.is_production()
    }
}

/// 装配诊断计划。
///
/// 校验顺序即「先问能不能、再问要多少」：先判时长与选择结果（结构性可行性），
/// 再算预算与影响。反过来会出现「预算算完了才发现一个方法都追不了」的浪费，
/// 更糟的是那份浪费的预算会被写进审计当成真实评估过的事实。
pub fn plan_trace(
    request: &TracePlanRequest,
    selection: &SelectionReport,
    global: &OnlineBudget,
) -> Result<DiagnosticPlan, TraceError> {
    if request.class_name.trim().is_empty() {
        return Err(JpaError::invalid_input(
            "计划请求缺类名：不得生成一份「追全部已加载类」的计划",
        )
        .with_exit_code(ExitCode::UsageError)
        .with_operation("diagnostics.planning.plan"));
    }
    if request.duration_secs == 0 {
        return Err(JpaError::invalid_input(
            "追踪时长为 0：要么给出正数时长，要么别建计划（0 会被下游读成「不限时」）",
        )
        .with_exit_code(ExitCode::UsageError)
        .with_operation("diagnostics.planning.plan"));
    }
    for kind in &request.events {
        if !kind.is_requested() {
            return Err(JpaError::invalid_input(
                "事件类别里出现 UNKNOWN：未知标签不得当成 ENTRY/EXIT/EXCEPTION 之一授权采集",
            )
            .with_exit_code(ExitCode::UsageError)
            .with_operation("diagnostics.planning.plan"));
        }
    }
    let Some(instance) = request.target.instance_id else {
        return Err(DiagnosticError::refuse(
            SafetyElement::PermissionCheck,
            format!(
                "目标 {} 无 JVM 实例身份，计划无法绑定 §8.1 的 Target 字段",
                request.target.audit_key()
            ),
        )
        .into_error());
    };
    let production = request.is_production();
    require_bounded_sampling(request.sampling, production)?;

    let grade = selection.grade();
    if selection.admitted.is_empty() {
        return Err(JpaError::with_kind(
            ErrorKind::UnsupportedVersion,
            format!(
                "选择结果为空（支持度 {}）：{} 个方法因无 -g / 无 LineNumberTable 被排除，动态方法追踪在该目标上不可执行",
                grade.label(),
                selection.unsupported
            ),
        )
        .with_exit_code(ExitCode::CapabilityUnsupported)
        .with_operation("diagnostics.planning.plan"));
    }

    let disclosure = derive_sizing(selection, request.sampling, request.duration_secs, global);
    let budget = budget_for(&disclosure.sizing);
    reconcile_with_global(&budget, global)?;
    require_bounded(&budget, production)?;

    let mut plan = DiagnosticPlan::new(format!(
        "动态方法追踪 {}#{}（{} 个可追方法，{} 秒）",
        request.class_name,
        request.method_name.as_deref().unwrap_or("*"),
        selection.admitted.len(),
        request.duration_secs
    ));
    plan.target = Some(instance);
    plan.steps = step_inventory()
        .iter()
        .enumerate()
        .map(|(index, (action, required))| DiagnosticStep {
            ordinal: index as u32 + 1,
            action: (*action).to_string(),
            // 前置条件只写「上一步必须完成」这一条可判定关系，不写形容词。
            precondition: Some(if index == 0 {
                "目标进程存在且可 attach".to_string()
            } else {
                format!("步骤 {}（{}）已完成", index, step_inventory()[index - 1].0)
            }),
            required: *required,
        })
        .collect();
    plan.required_capabilities = vec![CapabilityKind::Attach, CapabilityKind::JvmtiAgent];
    plan.data_sources = vec!["jvmti-method-events".to_string()];
    plan.sampling_strategy = Some(describe_sampling(
        request.sampling,
        disclosure.was_clamped(),
    ));
    plan.duration_ms = Some(request.duration_secs.saturating_mul(1_000));
    plan.budget = budget;
    plan.risk_assessment = Some(estimate_impact(&disclosure.sizing, grade));
    plan.authorization_requirements = authorization_requirements(production, grade);
    plan.stop_conditions = StopConditions {
        duration_reached: true,
        budget_exceeded: true,
        identity_changed: true,
        circuit_broken: true,
        custom_condition: None,
    };
    Ok(plan)
}

/// 步骤清单的对外视图（用例与调用方共用同一份常量）。
#[must_use]
pub const fn step_inventory() -> [StepSpec; PLAN_STEP_COUNT] {
    STEP_INVENTORY
}

/// 采样策略的计划文本（§8.1 `Sampling Strategy` 要求写「本次计划怎么采」）。
fn describe_sampling(sampling: SamplingStrategy, clamped: bool) -> String {
    let head = match sampling {
        SamplingStrategy::All => "ALL（全量）".to_string(),
        SamplingStrategy::RateLimited { max_events_per_sec } => {
            format!("RATE_LIMITED（{max_events_per_sec} 条/秒）")
        }
        SamplingStrategy::CountSampled { every_n } => {
            format!("COUNT_SAMPLED（每 {every_n} 次一条）")
        }
        SamplingStrategy::Unspecified => "UNSPECIFIED（由全局上限兜底）".to_string(),
    };
    if clamped {
        format!("{head}；已按全局事件速率上限钳制，实际速率低于请求值")
    } else {
        head
    }
}

/// 授权要求文本（§8.1 `Authorization Requirements`）。
///
/// 与 `required_capabilities` 的分工在 `domain` 那边已经钉死：能力描述「能不能采」，
/// 这里描述「必须拿到哪种授权」，所以两条文本都必须指向可核对的对象而不是形容词。
fn authorization_requirements(production: bool, grade: SupportGrade) -> Vec<String> {
    let mut requirements = vec![
        "JVMTI agent 装载授权（agent 以文件路径装入目标进程，需 DynamicAgentLoad 许可）"
            .to_string(),
        "字节码重变换授权（retransform 改变目标类的运行形态）".to_string(),
    ];
    if production {
        requirements.push(
            "生产环境一次性审批令牌（JPA-05-007 §5.2：一令牌一操作，用完即失效）".to_string(),
        );
        requirements
            .push("目标身份二次确认（§20.5 第一条：执行前重新取证，PID 复用即停）".to_string());
    }
    if grade == SupportGrade::PartiallySupported {
        requirements
            .push("部分支持的显式接受（存在被排除的方法，用户必须知道追到的是子集）".to_string());
    }
    requirements
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::element_of;
    use crate::target::JvmTarget;
    use jpa_domain::class::ClassIdentity;
    use jpa_domain::method::MethodIdentity;
    use jpa_kernel::JvmInstanceId;
    use jpa_security::EnvironmentLevel;

    fn instance() -> JvmInstanceId {
        JvmInstanceId::parse("01a241da-44cf-71d8-a355-1ee70e81f7db").expect("固定 UUID")
    }

    fn target(environment: EnvironmentLevel) -> JvmTarget {
        JvmTarget::identified(1234, instance(), 1_700_000_000_000, 501, "App", environment)
    }

    fn selection(admitted: usize, unsupported: usize) -> SelectionReport {
        let identity = MethodIdentity {
            class_identity: ClassIdentity {
                jvm_instance_id: instance(),
                class_loader_id: None,
                internal_name: "com/example/OrderService".to_string(),
                definition_version: Some(1),
            },
            name: "createOrder".to_string(),
            descriptor: Some("()V".to_string()),
        };
        SelectionReport {
            admitted: vec![identity; admitted],
            classes_matched: 1,
            unsupported,
            dropped_for_missing_descriptor: 0,
            dropped_for_inadmissible_identity: 0,
            notes: None,
        }
    }

    fn request(environment: EnvironmentLevel) -> TracePlanRequest {
        TracePlanRequest::new(
            target(environment),
            "com.example.OrderService",
            Some("createOrder".to_string()),
            Some("()V".to_string()),
            vec![MethodEventKind::Entry, MethodEventKind::Exit],
            SamplingStrategy::RateLimited {
                max_events_per_sec: 500,
            },
            60,
        )
    }

    #[test]
    fn the_step_list_is_fixed_counted_and_ordered() {
        let steps = step_inventory();
        assert_eq!(steps.len(), PLAN_STEP_COUNT);
        assert_eq!(PLAN_STEP_COUNT, 12, "加步骤要同时加反证，改这里必须过评审");
        assert_eq!(
            steps.iter().filter(|(_, required)| *required).count(),
            12,
            "动态方法追踪的每一步都是必需步：可选项会被读成「可以不做」"
        );
        assert_eq!(steps[0].0, "attach");
        assert_eq!(steps[steps.len() - 1].0, "audit.seal", "收尾必须是审计封存");
    }

    #[test]
    fn a_plan_fills_every_capability_field_of_the_spec() {
        let plan = plan_trace(
            &request(EnvironmentLevel::Development),
            &selection(2, 0),
            &OnlineBudget::default(),
        )
        .expect("开发环境计划");
        // §8.1 十二字段逐个点名。
        assert!(!plan.objective.is_empty());
        assert_eq!(
            plan.target,
            Some(instance()),
            "Target 绑的是实例身份不是 PID"
        );
        assert_eq!(plan.steps.len(), PLAN_STEP_COUNT);
        assert_eq!(plan.required_step_count(), PLAN_STEP_COUNT);
        assert_eq!(
            plan.required_capabilities,
            vec![CapabilityKind::Attach, CapabilityKind::JvmtiAgent]
        );
        assert_eq!(plan.data_sources, vec!["jvmti-method-events".to_string()]);
        assert!(plan
            .sampling_strategy
            .as_ref()
            .is_some_and(|text| text.contains("RATE_LIMITED")));
        assert_eq!(plan.duration_ms, Some(60_000));
        assert_eq!(plan.budget.max_event_rate, Some(500));
        assert!(plan.risk_assessment.is_some(), "§4.8 不得以未评估继续执行");
        assert!(!plan.authorization_requirements.is_empty());
        assert_eq!(
            plan.stop_conditions,
            StopConditions {
                duration_reached: true,
                budget_exceeded: true,
                identity_changed: true,
                circuit_broken: true,
                custom_condition: None,
            },
            "四条停止条件全开（JPA-05-001 §8.3）"
        );
        assert!(jpa_domain::is_readable(&plan.schema_version));
    }

    #[test]
    fn production_adds_the_approval_and_identity_requirements() {
        let plan = plan_trace(
            &request(EnvironmentLevel::Production),
            &selection(2, 1),
            &OnlineBudget::default(),
        )
        .expect("生产计划");
        let text = plan.authorization_requirements.join("\n");
        assert!(text.contains("一次性审批令牌"), "{text}");
        assert!(text.contains("目标身份二次确认"), "{text}");
        assert!(
            text.contains("部分支持"),
            "有排除项就必须要求用户显式接受子集：{text}"
        );
        assert_eq!(
            plan.sampling_strategy.as_deref(),
            Some("RATE_LIMITED（500 条/秒）"),
            "未钳制时不得写「已钳制」"
        );
    }

    #[test]
    fn an_empty_selection_is_an_unsupported_capability_not_a_generic_failure() {
        // Test Plan 点名：无 -g 判 UNSUPPORTED，不伪造事件。错误类别必须是「能力不足」。
        let err = plan_trace(
            &request(EnvironmentLevel::Development),
            &selection(0, 5),
            &OnlineBudget::default(),
        )
        .expect_err("一个都追不了不得生成计划");
        assert_eq!(err.kind(), ErrorKind::UnsupportedVersion);
        assert_eq!(err.exit_code(), ExitCode::CapabilityUnsupported);
        assert!(
            err.summary().contains("5 个方法因无 -g"),
            "{}",
            err.summary()
        );
    }

    #[test]
    fn a_production_request_with_unbounded_sampling_is_refused() {
        // 反证：资源预算要素必须真的能拒（只有正例等于没门禁）。
        let mut req = request(EnvironmentLevel::Production);
        req.sampling = SamplingStrategy::All;
        let err = plan_trace(&req, &selection(2, 0), &OnlineBudget::default())
            .expect_err("生产环境全量采样必须判红");
        assert_eq!(element_of(&err), SafetyElement::ResourceBudget);
        assert_eq!(err.exit_code(), ExitCode::ResourceLimit);
    }

    #[test]
    fn a_target_without_identity_cannot_be_planned() {
        let mut req = request(EnvironmentLevel::Development);
        req.target = JvmTarget::by_pid(4321, "App", EnvironmentLevel::Development);
        let err = plan_trace(&req, &selection(1, 0), &OnlineBudget::default())
            .expect_err("§8.1 的 Target 字段无从填写");
        assert_eq!(element_of(&err), SafetyElement::PermissionCheck);
    }

    #[test]
    fn an_empty_class_name_or_zero_duration_never_yields_a_plan() {
        let global = OnlineBudget::default();
        let mut req = request(EnvironmentLevel::Development);
        req.class_name = "  ".to_string();
        let err = plan_trace(&req, &selection(1, 0), &global).expect_err("空类名必须拒");
        assert_eq!(err.exit_code(), ExitCode::UsageError);

        req = request(EnvironmentLevel::Development);
        req.duration_secs = 0;
        let err = plan_trace(&req, &selection(1, 0), &global).expect_err("0 秒必须拒");
        assert_eq!(err.exit_code(), ExitCode::UsageError);

        req = request(EnvironmentLevel::Development);
        req.events.push(MethodEventKind::Unknown);
        plan_trace(&req, &selection(1, 0), &global).expect_err("未知事件标签不得被当成已授权类别");
    }

    #[test]
    fn the_clamping_is_written_into_the_plan_text() {
        let mut tight = OnlineBudget::default();
        tight.max_event_rate_per_sec = 100;
        let plan = plan_trace(
            &request(EnvironmentLevel::Development),
            &selection(1, 0),
            &tight,
        )
        .expect("钳制后仍可计划");
        assert_eq!(plan.budget.max_event_rate, Some(100), "计划里写的是生效值");
        assert!(
            plan.sampling_strategy
                .as_ref()
                .is_some_and(|text| text.contains("已按全局事件速率上限钳制")),
            "钳过就必须写在计划文本里：{}",
            plan.sampling_strategy.unwrap_or_default()
        );
    }
}
