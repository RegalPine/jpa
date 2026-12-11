//! `JPA-09-004 §17.5` 的**八项安全实验**，一项一个端到端用例（WP-P7-012 的交付面）。
//!
//! # 为什么这一组用例住在 `tests/` 而不是 `src` 的单测里
//!
//! `policy/security.rs` 那四十余条单测回答的是「**这一环接上线了吗**」——它们可以直接
//! 摸私有字段、只构造一个要素的输入。而 §17.5 要验的是「**一次真实调用从头走到尾，
//! 这一项会不会真的拦得住**」：闸门 → 幂等台账 → `jpa-task` 投递 → 探针台账 → 事件通道。
//! 只有跨模块的集成用例能同时走到这五段，任何一段没接上都会在这里红。
//!
//! # 八项与用例的对应关系
//!
//! 清单住在 [`jpa_diagnostics::policy::SECURITY_EXPERIMENTS`]（标签 → 用例名），
//! [`the_eight_experiment_labels_are_all_pinned_by_a_real_test`] 拿**本文件的源码文本**
//! 逐条断言那个 `fn` 存在。这不是形式主义：Rust 无法在运行时枚举本二进制里的
//! `#[test]` 名（偏差 **D-202**），于是「用例被删了或改名了」只能靠 grep 自己来防——
//! 否则这张表会在某一天变成一份假账，而 §17.5 的对账恰恰要拿它当依据。
//!
//! # 全部用例都不碰真 JVM
//!
//! 装载器与控制器是本文件里的假件（真机臂住在 `poc/poc-14-diag-safety/`）。CI 没有
//! JDK 也必须全绿——这是计划 §Stage 7 的出口条件之一，不是「顺手写的便利」。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use jpa_audit::{MemoryAuditSink, SecuredAuditLog};
use jpa_collector_core::budget::OnlineBudget;
use jpa_contracts::NullProgressSink;
use jpa_diagnostics::api::{
    create_task, disk_headroom_ok, handle_recovery, CallContext, IdempotencyLedger,
    MethodSelectorDto, RecoveryTrigger, SamplingDto, TaskReceipt, TraceTaskRequest,
};
use jpa_diagnostics::ingestion::{
    build_bye, build_hello, hello_cap, AgentBye, CloseCause, CtlCommand, CtlKind, Ingested,
    Receiver, ReceiverPolicy, StopCause, TOKEN_BYTES,
};
use jpa_diagnostics::planning::{plan_trace, TracePlanRequest};
use jpa_diagnostics::policy::{
    GateInputs, GateReport, SafetyGate, Subject, TracePermission, GATE_ORDER, SECURITY_EXPERIMENTS,
};
use jpa_diagnostics::probe::lifecycle::is_timeout;
use jpa_diagnostics::probe::ProbeId;
use jpa_diagnostics::probe::{
    MethodEventKind, MethodProbe, ProbeController, ProbeInstallResult, ProbeInstaller,
    ProbeLifecycle, ProbeRemovalResult, ProbeState, SamplingStrategy, SelectionReport, StopOutcome,
    TimeoutPolicy,
};
use jpa_diagnostics::target::JvmTarget;
use jpa_diagnostics::{element_of, SafetyElement, TraceError};
use jpa_domain::capability::SupportGrade;
use jpa_domain::class::ClassIdentity;
use jpa_domain::diagnostic::{CancelReason, DiagnosticPlan};
use jpa_domain::method::MethodIdentity;
use jpa_kernel::{JvmInstanceId, Timestamp};
use jpa_security::{
    Approval, ApprovalScope, ApprovalStore, Approver, Capability, DenyAllAuthorization,
    EnvironmentLevel, MemoryApprovalStore, RiskLevel,
};
use jpa_task::worker::WorkerHost;
use jpa_task::{
    FairnessPolicy, InMemoryTaskRepository, ResourceBudget, ResourceQuota, TaskFilter, TaskManager,
    TaskState,
};

/// 固定时刻：所有用例共用，避免「跑在午夜附近的偶发红」。
const AT: i64 = 1_700_000_000_000;
/// 事件速率：闸门与计划的采样档都用它，两处取不同值会让预算要素判的不是本次请求。
const RATE: u64 = 500;

// ───────────────────────────── 夹具与假件 ─────────────────────────────

fn instance() -> JvmInstanceId {
    JvmInstanceId::parse("01a241da-44cf-71d8-a355-1ee70e81f7db").expect("固定的合法 UUID")
}

fn target() -> JvmTarget {
    JvmTarget::identified(
        4321,
        instance(),
        AT,
        501,
        "com.example.OrderService",
        EnvironmentLevel::Development,
    )
}

fn method() -> MethodIdentity {
    MethodIdentity {
        class_identity: ClassIdentity {
            jvm_instance_id: instance(),
            class_loader_id: None,
            internal_name: "com/example/OrderService".to_string(),
            definition_version: Some(1),
        },
        name: "createOrder".to_string(),
        descriptor: Some("()V".to_string()),
    }
}

fn selection() -> SelectionReport {
    SelectionReport {
        admitted: vec![method()],
        classes_matched: 1,
        unsupported: 0,
        dropped_for_missing_descriptor: 0,
        dropped_for_inadmissible_identity: 0,
        notes: None,
    }
}

fn plan() -> DiagnosticPlan {
    let plan_request = TracePlanRequest::new(
        target(),
        "com.example.OrderService",
        Some("createOrder".to_string()),
        Some("()V".to_string()),
        vec![MethodEventKind::Entry, MethodEventKind::Exit],
        SamplingStrategy::RateLimited {
            max_events_per_sec: RATE,
        },
        60,
    );
    plan_trace(&plan_request, &selection(), &OnlineBudget::default()).expect("夹具必须出得了计划")
}

fn probe() -> MethodProbe {
    MethodProbe::declare(
        target(),
        method(),
        vec![MethodEventKind::Entry, MethodEventKind::Exit],
        SamplingStrategy::RateLimited {
            max_events_per_sec: RATE,
        },
        AT,
    )
}

/// 一条已批准、未消费的审批令牌（高影响档的「先授权后执行」靠它满足）。
fn approved(jvm: &JvmTarget) -> Arc<MemoryApprovalStore> {
    let store = Arc::new(MemoryApprovalStore::default());
    let now = Timestamp::from_unix_millis(AT);
    let mut record = Approval::request(
        Approver::human("alice"),
        Capability::DynamicMethodTrace,
        jvm.audit_key(),
        ApprovalScope::default(),
        RiskLevel::R3,
        &now,
    );
    record
        .grant(&Approver::human("bob"), "本次追踪需要", 600, &now)
        .expect("批准")
        .expect("R3 单枚令牌即可");
    store.save(&record).expect("落盘");
    store
}

fn inputs<'a>(
    subject: &'a Subject,
    jvm: &'a JvmTarget,
    plan: &'a DiagnosticPlan,
    scope: &'a ApprovalScope,
) -> GateInputs<'a> {
    GateInputs::new(
        subject,
        Capability::DynamicMethodTrace,
        jvm,
        plan,
        SamplingStrategy::RateLimited {
            max_events_per_sec: RATE,
        },
        scope,
        true,
        AT,
        AT,
    )
}

/// 一律授予的授权台账（反证靠**换实现**而不是改这里）。
struct GrantAll;

impl jpa_security::Authorization for GrantAll {
    fn is_granted(&self, _principal: &str, _capability: Capability, _target: &str) -> bool {
        true
    }
}

/// 装载器假件：可注入失败，并数出被调了几次（次数本身就是安全结论的一部分）。
struct FakeInstaller {
    fail: bool,
    calls: AtomicUsize,
}

impl FakeInstaller {
    fn new(fail: bool) -> Self {
        Self {
            fail,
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
            return Err(jpa_kernel::JpaError::timeout("agent 未应答装载指令"));
        }
        Ok(ProbeInstallResult {
            probe_id: probe.id.as_str().to_string(),
            installed_count: 1,
            unsupported_count: 0,
            installed_methods: vec![probe.method.clone()],
            grade: SupportGrade::Supported,
            notes: None,
        })
    }
}

/// 控制器假件：三个计数器 + 可注入 stop 失败。
#[derive(Default)]
struct FakeController {
    activate: AtomicUsize,
    stop: AtomicUsize,
    remove: AtomicUsize,
    fail_stop: bool,
}

impl FakeController {
    fn calls(&self) -> (usize, usize, usize) {
        (
            self.activate.load(Ordering::SeqCst),
            self.stop.load(Ordering::SeqCst),
            self.remove.load(Ordering::SeqCst),
        )
    }
}

impl ProbeController for FakeController {
    fn activate(&self, _probe_id: &str) -> Result<(), TraceError> {
        self.activate.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn stop(&self, _probe_id: &str) -> Result<(), TraceError> {
        self.stop.fetch_add(1, Ordering::SeqCst);
        if self.fail_stop {
            return Err(jpa_kernel::JpaError::timeout("stop 未在时限内应答"));
        }
        Ok(())
    }

    fn remove(&self, probe_id: &str) -> Result<ProbeRemovalResult, TraceError> {
        self.remove.fetch_add(1, Ordering::SeqCst);
        Ok(ProbeRemovalResult {
            probe_id: probe_id.to_string(),
            removed: true,
            residual_events: 0,
            state_after: ProbeState::Removed,
            notes: None,
        })
    }
}

/// 一次实验的全部上下文：闸门协作件、调度器、探针台账。
struct Fixture {
    subject: Subject,
    target: JvmTarget,
    plan: DiagnosticPlan,
    scope: ApprovalScope,
    sink: Arc<MemoryAuditSink>,
    log: Arc<SecuredAuditLog>,
    manager: TaskManager,
    lifecycle: ProbeLifecycle,
    probe_id: ProbeId,
}

impl Fixture {
    fn new() -> Self {
        let jvm = target();
        let sink = Arc::new(MemoryAuditSink::new());
        let log = Arc::new(SecuredAuditLog::new(sink.clone()));
        let repository = Arc::new(InMemoryTaskRepository::new());
        let host = Arc::new(WorkerHost::new(1, 4, 2));
        let manager = TaskManager::new(
            repository,
            Arc::new(NullProgressSink),
            host,
            ResourceBudget::new(
                ResourceQuota {
                    cpu_units: 4,
                    // 额度要盖得住一份真实申请：`ResourceRequest::minimal()` 就要 64 MiB。
                    memory_bytes: 256 * 1024 * 1024,
                    io_weight: 1,
                    disk_bytes: 256 * 1024 * 1024,
                },
                ResourceQuota::zero(),
            ),
            FairnessPolicy::default(),
        );
        Self {
            probe_id: probe().id,
            subject: Subject::human("alice"),
            scope: ApprovalScope::default(),
            plan: plan(),
            target: jvm,
            sink,
            log,
            manager,
            lifecycle: ProbeLifecycle::new(),
        }
    }

    /// 默认闸门：全授予 + 有审批令牌 + 默认预算与超时。
    fn gate(&self) -> SafetyGate {
        SafetyGate::new(
            Arc::new(GrantAll),
            Arc::new(jpa_security::DefaultPolicy),
            approved(&self.target),
            self.log.clone(),
        )
    }

    fn inputs(&self) -> GateInputs<'_> {
        inputs(&self.subject, &self.target, &self.plan, &self.scope)
    }

    /// 走一次全过的闸门，交出报告（八条齐备是后续用例的前提）。
    fn admit(&self) -> GateReport {
        self.gate()
            .admit(&self.inputs())
            .expect("夹具必须装配得出报告")
    }

    fn request(&self) -> TraceTaskRequest {
        TraceTaskRequest::new(
            self.target.instance_id.expect("已识别目标").to_string(),
            MethodSelectorDto {
                class_name: "com.example.OrderService".to_string(),
                method_name: Some("createOrder".to_string()),
                descriptor: Some("()V".to_string()),
            },
            vec![MethodEventKind::Entry, MethodEventKind::Exit],
            SamplingDto {
                strategy: "RATE_LIMITED".to_string(),
                max_events_per_sec: Some(RATE),
                every_n: None,
            },
            60,
        )
    }

    fn call<'a>(&'a self, granted: &'a [TracePermission]) -> CallContext<'a> {
        CallContext {
            target: &self.target,
            plan: &self.plan,
            granted,
            subject: &self.subject,
            workspace: jpa_kernel::WorkspaceId::new(),
            now_millis: AT,
        }
    }

    /// 建一个已提交的任务：`jpa-task` 里必须真的多出一条记录。
    fn submit(&self, ledger: &mut IdempotencyLedger, gate: &GateReport) -> TaskReceipt {
        let granted: Vec<TracePermission> = TracePermission::ALL
            .into_iter()
            .filter(|permission| permission.is_grantable())
            .collect();
        create_task(
            &self.manager,
            gate,
            ledger,
            &self.request(),
            &self.call(&granted),
        )
        .expect("准入必须通过")
    }

    /// 把探针装上去并激活：此后台账里有一条「在产」探针，恢复路径才有残留可数。
    fn make_probe_producing(&self) {
        let declared = probe();
        assert_eq!(declared.id, self.probe_id, "夹具身份必须与记录下来的同源");
        self.lifecycle
            .install(&FakeInstaller::new(false), declared, AT)
            .expect("装载成功");
        let controller = FakeController::default();
        self.lifecycle
            .activate(&controller, &self.probe_id, AT, AT, AT)
            .expect("激活成功");
        assert!(self.lifecycle.producing().contains(&self.probe_id));
    }
}

// ─────────────────────────── §17.5 八项实验 ───────────────────────────

/// 实验 1「未授权操作拒绝」：缺审批 + 一律拒绝的授权台账 ⇒ 闸门拦下，任务一条都没建。
///
/// 这里刻意把 §17.3 的 `TracePermission` 全发齐：要证明的是「有权限 ≠ 有授权」——
/// 一个拿着全部权限却没拿到用户审批的调用者必须在闸门就被拦住。
#[test]
fn exp1_unauthorized_operation_is_refused_before_anything_is_submitted() {
    let fixture = Fixture::new();
    let refused = SafetyGate::new(
        Arc::new(DenyAllAuthorization),
        Arc::new(jpa_security::DefaultPolicy),
        // 空审批台账：没有任何一条已批准的审批记录。
        Arc::new(MemoryApprovalStore::default()),
        fixture.log.clone(),
    );
    let report = refused
        .admit(&fixture.inputs())
        .expect("报告装配本身不得失败");
    assert!(!report.is_admitted(), "未授权必须判红");
    let refusals = report.refusals();
    assert!(
        refusals.contains(&SafetyElement::UserAuthorization),
        "缺审批必须挂在用户授权这一环，实际判红：{refusals:?}"
    );
    assert!(
        refusals.contains(&SafetyElement::PermissionCheck),
        "台账一律拒绝必须挂在权限验证这一环，实际判红：{refusals:?}"
    );
    assert!(report.covers_all_elements(), "判红也要八条齐备");

    // 闸门结论原样交给 API 面：拒绝必须落在 PERMISSION_VALIDATION 约束上。
    let mut ledger = IdempotencyLedger::new();
    let granted: Vec<TracePermission> = TracePermission::ALL
        .into_iter()
        .filter(|permission| permission.is_grantable())
        .collect();
    let rejection = create_task(
        &fixture.manager,
        &report,
        &mut ledger,
        &fixture.request(),
        &fixture.call(&granted),
    )
    .expect_err("未授权的闸门结论不得建出任务");
    assert_eq!(rejection.constraint, "PERMISSION_VALIDATION");
    assert!(ledger.is_empty(), "被拒的请求不得进幂等台账");
    assert_eq!(
        fixture
            .manager
            .list(&TaskFilter::default())
            .expect("列表可读")
            .len(),
        0,
        "调度器里一条任务都不许多出来"
    );
    assert!(
        !fixture.sink.events().is_empty(),
        "未授权被拒也必须落审计事件：没有痕就查不到是谁试过"
    );
}

/// 实验 2「超预算操作拒绝」：计划本身合法，但全局预算把速率压到 1 条/秒 ⇒ 预算环判红。
#[test]
fn exp2_over_budget_operation_is_refused_by_the_gate() {
    let fixture = Fixture::new();
    let mut global = OnlineBudget::default();
    global.max_event_rate_per_sec = 1;
    let tight = fixture.gate().with_global_budget(global);
    let report = tight.admit(&fixture.inputs()).expect("报告装配不得失败");
    assert!(!report.is_admitted(), "越界速率必须判红");
    assert_eq!(
        report.refusals(),
        vec![SafetyElement::ResourceBudget],
        "只有预算一环该红：其余七环的判定不受全局速率影响"
    );

    let mut ledger = IdempotencyLedger::new();
    let granted: Vec<TracePermission> = TracePermission::ALL
        .into_iter()
        .filter(|permission| permission.is_grantable())
        .collect();
    let rejection = create_task(
        &fixture.manager,
        &report,
        &mut ledger,
        &fixture.request(),
        &fixture.call(&granted),
    )
    .expect_err("超预算不得建任务");
    assert_eq!(rejection.constraint, "RESPONSE_SIZE_LIMIT");

    // 反证的反证：默认全局预算下同一份计划必须放行，否则上面那条红是夹具自己写坏的。
    assert!(
        fixture
            .gate()
            .admit(&fixture.inputs())
            .expect("报告装配不得失败")
            .is_admitted(),
        "默认全局预算下同一份计划应当放行"
    );
}

/// 实验 3「用户取消」：`cancel` 只发信号，不得把「已发出」写成「已停止」。
///
/// 两条调度分支都要走到，因为它们各自会谎报不同的东西：
/// - **排队中**取消 → 调度侧立即出队终结（`CANCELLED_IN_QUEUE`），但探针还挂在目标上；
/// - **执行中**取消 → 只发协作信号（`CANCELLING`），执行体还没让出。
///
/// 取消的线上形状一并钉住：出站 `CANCEL` 帧的类别字节必须真是 `CtlKind::Cancel`。
#[test]
fn exp3_user_cancel_signals_without_claiming_already_stopped() {
    // 分支 A：任务仍在队列里，调度侧当场终结——但目标侧的探针不会自己消失。
    let queued = Fixture::new();
    let mut ledger = IdempotencyLedger::new();
    let receipt = queued.submit(&mut ledger, &queued.admit());
    queued.make_probe_producing();
    let outcome = handle_recovery(
        &queued.manager,
        &queued.lifecycle,
        receipt.task_id,
        &RecoveryTrigger::UserCancel,
        AT + 1_000,
    )
    .expect("用户取消可恢复");
    assert_eq!(outcome.path, "USER_CANCEL");
    assert_eq!(
        outcome.cancel_reason,
        Some(CancelReason::UserRequested.label())
    );
    assert!(!outcome.unilateral, "用户取消是人为中断");
    assert_eq!(
        outcome.cancel_effect,
        Some("CANCELLED_IN_QUEUE"),
        "未派发的任务出队即终结，实际 {outcome:?}"
    );
    assert!(
        outcome.partial && outcome.residual_probes == 1,
        "还有一条在产探针时必须报部分完成，实际 {outcome:?}"
    );
    assert!(
        outcome.needs_disclosure(),
        "调度态已是终态而目标侧仍有残留，这条缺口必须写进披露：{}",
        outcome.disclosure
    );

    // 分支 B：任务已派发（Running），取消只是把协作信号发出去。
    //
    // `jpa-task` 在 `cancel()` 内部就把 CANCELLING 收敛成 CANCELLED（同一函数里
    // `confirm_cancelled`），因此「还没让出」这件事**只能从 `cancel_effect` 读**，
    // 读 `status().state` 会永远看到 CANCELLED——这是本层刻意保留 effect 字段的原因。
    let running = Fixture::new();
    let mut ledger = IdempotencyLedger::new();
    let receipt = running.submit(&mut ledger, &running.admit());
    assert_eq!(
        running
            .manager
            .dispatch_next(&Timestamp::from_unix_millis(AT)),
        Some(receipt.task_id),
        "夹具必须能把任务真正推到执行中，否则这条分支验的是排队路径"
    );
    assert_eq!(
        running
            .manager
            .status(receipt.task_id)
            .expect("任务在册")
            .state,
        TaskState::Running
    );
    let flag = running
        .manager
        .cancel_flag(receipt.task_id)
        .expect("执行中的任务必有取消令牌");
    let outcome = handle_recovery(
        &running.manager,
        &running.lifecycle,
        receipt.task_id,
        &RecoveryTrigger::UserCancel,
        AT + 2_000,
    )
    .expect("运行中取消同样可恢复");
    assert_eq!(
        outcome.cancel_effect,
        Some("CANCELLING"),
        "运行中取消只能声称已发信号，实际 {outcome:?}"
    );
    assert!(
        outcome.partial && outcome.residual_probes == 0,
        "没有残留探针时，partial 必须由「执行体未让出」这一条撑起：{outcome:?}"
    );
    assert!(
        flag.load(std::sync::atomic::Ordering::SeqCst)
            && running.manager.is_cancelled(receipt.task_id),
        "信号必须真的落到工作侧的共享标志上，否则执行体永远等不到取消"
    );

    // 线上面：取消帧确实带魔数、确实是 CANCEL 类别，且不复用停止的类别码。
    let mut receiver = Receiver::new(ReceiverPolicy::new(instance(), [7u8; TOKEN_BYTES]));
    let frame = receiver.command(CtlCommand::Cancel {
        task_id: receipt.task_id,
    });
    let mut stopped = Receiver::new(ReceiverPolicy::new(instance(), [7u8; TOKEN_BYTES]));
    assert_eq!(&frame[0..4], b"JPA1", "出站帧同样要带魔数");
    assert_eq!(frame[4], CtlKind::Cancel.as_u8());
    assert_ne!(
        frame[4],
        stopped.command(CtlCommand::Stop {
            cause: StopCause::UserRequested
        })[4],
        "取消与停止是两条命令，合成一条就答不出「谁停的」"
    );
}

/// 实验 4「任务超时」：会话到点后既不再发指令，操作级迟到应答也不得记成成功。
#[test]
fn exp4_task_timeout_refuses_further_instructions() {
    let fixture = Fixture::new();
    let expired_policy = TimeoutPolicy {
        session_secs: 1,
        operation_secs: 5,
    };
    let tight = fixture.gate().with_timeout(expired_policy);
    let mut inputs = fixture.inputs();
    inputs.now_millis = AT + 2_000;
    let report = tight.admit(&inputs).expect("报告装配不得失败");
    assert_eq!(
        report.refusals(),
        vec![SafetyElement::Timeout],
        "到点只该红超时这一环"
    );

    // 生命周期面：会话到点后一条指令都不许发出去。
    let controller = FakeController::default();
    let lifecycle = ProbeLifecycle::with_timeout(TimeoutPolicy {
        session_secs: 1,
        operation_secs: 5,
    });
    let id = probe().id;
    lifecycle
        .install(&FakeInstaller::new(false), probe(), AT)
        .expect("装载成功");
    let error = lifecycle
        .activate(&controller, &id, AT, AT + 5_000, AT + 5_000)
        .expect_err("会话已过期，激活必须被拒");
    assert!(is_timeout(&error), "超时须归到 ErrorKind::Timeout");
    assert_eq!(element_of(&error), SafetyElement::Timeout);
    assert_eq!(controller.calls().0, 0, "到点之后不得再向 agent 发指令");

    // 操作级：指令发出去了但应答迟到，同样不得记成成功。
    let live = ProbeLifecycle::new();
    let late = MethodProbe::declare(
        target(),
        MethodIdentity {
            name: "pay".to_string(),
            ..method()
        },
        vec![MethodEventKind::Entry],
        SamplingStrategy::RateLimited {
            max_events_per_sec: RATE,
        },
        AT,
    );
    let late_id = late.id.clone();
    live.install(&FakeInstaller::new(false), late, AT)
        .expect("装载成功");
    let error = live
        .activate(&controller, &late_id, AT, AT, AT + 6_000)
        .expect_err("应答超过操作级上界");
    assert!(is_timeout(&error), "应答迟到按超时处理");
    assert_eq!(
        live.entry(&late_id).expect("条目保留").probe.state,
        ProbeState::Failed,
        "迟到应答要落到 FAILED，而不是假装 ACTIVE"
    );
}

/// 实验 5「JVM 连接断开」：断链是**单侧事件**，必须披露为部分结果而不是静默丢弃。
#[test]
fn exp5_connection_loss_is_unilateral_and_disclosed() {
    let fixture = Fixture::new();
    let mut ledger = IdempotencyLedger::new();
    let receipt = fixture.submit(&mut ledger, &fixture.admit());
    fixture.make_probe_producing();

    let token = [9u8; TOKEN_BYTES];
    let mut receiver = Receiver::new(ReceiverPolicy::new(instance(), token));
    let ingested = receiver
        .feed(&build_hello(
            Receiver::supported_major(),
            Receiver::supported_minor(),
            hello_cap::CANCEL_ACK | hello_cap::DISCARD_REPORT,
            4096,
            1,
            instance(),
            &token,
            "jpa-agent/0.5.0+fixture",
        ))
        .expect("握手必须成立");
    assert_eq!(ingested.len(), 1);
    // 活着的通道不允许重新握手（那会绕过身份校验）。
    assert!(
        receiver.restart().is_err(),
        "活跃通道上的 restart 必须被拒，否则任何一次重连都能换身份"
    );
    assert!(
        !receiver.faults().is_empty(),
        "被拒的 restart 也要留下一句说明"
    );

    // 对端发来一条形状非法的帧：断链而不是丢弃。
    let cause = receiver.feed(&[0u8; 9]).expect_err("非法魔数必须断链");
    assert!(
        matches!(cause, CloseCause::MalformedFrame(_)),
        "实际归因：{cause:?}"
    );
    // 断链之后才允许重连，且重连要把旧身份冲掉。
    receiver.restart().expect("已断开的通道允许重新握手");
    assert!(receiver.hello().is_none(), "重连后旧身份不得残留");

    let outcome = handle_recovery(
        &fixture.manager,
        &fixture.lifecycle,
        receipt.task_id,
        &RecoveryTrigger::Disconnect,
        AT + 2_000,
    )
    .expect("断连可恢复");
    assert_eq!(outcome.path, "COLLECTOR_DISCONNECT");
    assert!(outcome.unilateral, "断连不是用户停的");
    assert_eq!(
        outcome.cancel_reason,
        Some(CancelReason::CollectorFault.label())
    );
    assert!(
        outcome.needs_disclosure(),
        "断连必须产出可披露缺口：{outcome:?}"
    );
}

/// 实验 6「磁盘空间不足」：判定是**实测**出来的，且只在真不足时才取消。
#[test]
fn exp6_disk_shortfall_is_measured_before_it_cancels_the_run() {
    let dir = tempfile::tempdir().expect("临时目录");
    let fixture = Fixture::new();
    let mut ledger = IdempotencyLedger::new();
    let receipt = fixture.submit(&mut ledger, &fixture.admit());
    let state_after_submit = fixture.manager.status(receipt.task_id).expect("在册").state;

    // 正例：水位 0，真实余量必然容得下 1 字节 ⇒ 任务继续，不产生任何取消。
    let ok = handle_recovery(
        &fixture.manager,
        &fixture.lifecycle,
        receipt.task_id,
        &RecoveryTrigger::DiskShort {
            path: dir.path().to_path_buf(),
            needed_bytes: 1,
            watermark_bytes: 0,
        },
        AT + 3_000,
    )
    .expect("磁盘判定");
    assert_eq!(ok.cancel_reason, None, "余量充足时不得取消任务");
    assert!(ok.disclosure.contains("任务继续"), "{}", ok.disclosure);
    assert_eq!(
        fixture.manager.status(receipt.task_id).expect("在册").state,
        state_after_submit,
        "正例不得改动任务态"
    );

    // 反例：水位抬到超过可用量 ⇒ 写前即拒，不等写失败之后再回滚。
    let short = handle_recovery(
        &fixture.manager,
        &fixture.lifecycle,
        receipt.task_id,
        &RecoveryTrigger::DiskShort {
            path: dir.path().to_path_buf(),
            needed_bytes: u64::MAX / 2,
            watermark_bytes: u64::MAX / 2,
        },
        AT + 4_000,
    )
    .expect("不足路径");
    assert_eq!(short.path, "DISK_SHORTFALL");
    assert_eq!(
        short.cancel_reason,
        Some(CancelReason::BudgetExceeded.label())
    );
    assert!(short.unilateral, "预算截断不是用户停的");
    assert!(
        disk_headroom_ok(dir.path(), u64::MAX / 2, u64::MAX).is_some(),
        "同一份判定要能被 API 面复用，而不是只有恢复路径读得到余量"
    );
}

/// 实验 7「进程退出」：agent 报 `BYE(TARGET_EXITING)` 时必须读成「目标已不在」，
/// 并且此后不再重试装载。
#[test]
fn exp7_target_process_exit_is_read_as_target_gone() {
    let fixture = Fixture::new();
    let mut ledger = IdempotencyLedger::new();
    let receipt = fixture.submit(&mut ledger, &fixture.admit());
    fixture.make_probe_producing();

    let token = [3u8; TOKEN_BYTES];
    let mut receiver = Receiver::new(ReceiverPolicy::new(instance(), token));
    receiver
        .feed(&build_hello(
            Receiver::supported_major(),
            Receiver::supported_minor(),
            0,
            1024,
            1,
            instance(),
            &token,
            "jpa-agent/0.5.0+fixture",
        ))
        .expect("握手必须成立");
    let ingested = receiver.feed(&build_bye(2, 17)).expect("BYE 是合法帧");
    assert_eq!(ingested.len(), 1);
    let Ingested::Bye(bye) = &ingested[0] else {
        panic!("第二帧应当是 BYE，实际 {ingested:?}");
    };
    assert_eq!(*bye, AgentBye::TargetExiting);
    assert!(bye.means_target_gone(), "TARGET_EXITING 必须被读成目标已走");

    let outcome = handle_recovery(
        &fixture.manager,
        &fixture.lifecycle,
        receipt.task_id,
        &RecoveryTrigger::TargetExit,
        AT + 5_000,
    )
    .expect("目标退出可恢复");
    assert_eq!(outcome.path, "TARGET_EXIT");
    assert!(outcome.unilateral);
    assert_eq!(
        outcome.cancel_reason,
        Some(CancelReason::IdentityChanged.label())
    );
    assert!(
        outcome.disclosure.contains("不再重试装载"),
        "目标退出的披露要说明不再重试：{}",
        outcome.disclosure
    );
}

/// 实验 8「诊断失败恢复」：装载失败后条目保留、可恢复，且**只有目标还活着**才允许重试。
#[test]
fn exp8_failed_load_recovers_only_against_a_live_target() {
    let lifecycle = ProbeLifecycle::new();
    let declared = probe();
    let id = declared.id.clone();
    let broken = FakeInstaller::new(true);
    lifecycle
        .install(&broken, declared.clone(), AT)
        .expect_err("装载失败必须上抛");
    assert_eq!(broken.calls(), 1);
    let entry = lifecycle.entry(&id).expect("条目必须保留");
    assert_eq!(
        entry.probe.state,
        ProbeState::Failed,
        "失败就删记录会让「装上去的东西拆干净了吗」再也答不出来"
    );
    assert!(!entry.history.is_empty(), "台账要留下这次失败的时刻与轨迹");

    // 目标已不可达 ⇒ 拒绝重试（不得在已死的 JVM 上反复 retransform）。
    let controller = FakeController::default();
    let error = lifecycle
        .recover(&controller, &id, false, AT + 1_000)
        .expect_err("目标不可达时不得恢复重试");
    assert!(
        error.summary().contains("不可达"),
        "拒绝理由要说清是目标不可达：{}",
        error.summary()
    );
    assert_eq!(controller.calls().2, 0, "不可达时连撤销都不许发出去");

    // 目标仍在 ⇒ 先撤掉半装载，再重新 install 回到 INSTALLED，并可激活。
    lifecycle
        .recover(&controller, &id, true, AT + 2_000)
        .expect("目标存活即可恢复");
    assert_eq!(controller.calls().2, 1, "恢复动作必须先 remove 一次半装载");
    let healthy = FakeInstaller::new(false);
    lifecycle
        .install(&healthy, declared, AT + 3_000)
        .expect("重试必须成功");
    assert_eq!(healthy.calls(), 1, "恢复只重装载一次");
    lifecycle
        .activate(&controller, &id, AT, AT + 3_000, AT + 3_000)
        .expect("重装载后即可激活");
    assert_eq!(
        lifecycle.entry(&id).expect("条目在册").probe.state,
        ProbeState::Active
    );
    assert_eq!(lifecycle.producing(), vec![id.clone()]);

    // 停止幂等：已 STOPPED 再停一次不得向 agent 发第二条 stop。
    lifecycle
        .stop(&controller, &id, AT + 4_000, AT + 4_000)
        .expect("停止");
    let after_first = controller.calls().1;
    assert_eq!(
        lifecycle
            .stop(&controller, &id, AT + 5_000, AT + 5_000)
            .expect("停止"),
        StopOutcome::Noop(ProbeState::Stopped),
        "重复停止必须是空操作而不是再发一条指令"
    );
    assert_eq!(controller.calls().1, after_first);
}

/// 表面对账：八条标签互不重复，且每条都指到一个真实存在的 `fn`。
#[test]
fn the_eight_experiment_labels_are_all_pinned_by_a_real_test() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/safety_experiments.rs");
    let source = std::fs::read_to_string(path).expect("本文件的源码必须读得回来");
    assert_eq!(
        SECURITY_EXPERIMENTS.len(),
        8,
        "§17.5 给了八项，少一项就是没交付"
    );
    for (label, test_name) in SECURITY_EXPERIMENTS {
        assert!(
            label == label.to_ascii_uppercase().as_str(),
            "实验标签 {label} 要沿用落盘大写的口径"
        );
        let needle = format!("fn {test_name}(");
        assert!(
            source.contains(&format!("#[test]\n{needle}")),
            "表里写了 {label} 由 `{test_name}` 钉住，但本文件里找不到紧跟 #[test] 的\
             这个 fn：用例被删了或改名了，§17.5 的对账表已经变成假账"
        );
    }
    let mut labels: Vec<&str> = SECURITY_EXPERIMENTS
        .iter()
        .map(|(label, _)| *label)
        .collect();
    labels.sort_unstable();
    labels.dedup();
    assert_eq!(labels.len(), 8, "八项实验的标签不得重复");
    assert_eq!(
        GATE_ORDER.len(),
        8,
        "八要素与八项实验各是八条，词表不许混用"
    );
}
