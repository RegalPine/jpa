//! `planning::budget` —— 追踪预算的推导与核算（`JPA-05-002 §19.1` 的 `planning/budget.rs`，
//! 同时是 WP-P7-012 八要素之一「资源预算」的接线处）。
//!
//! 本文件只做三件事：
//!
//! 1. 把请求参数折算成 [`domain::diagnostic::ResourceBudget`] 的六项上界
//!    （[`budget_for`]）——六项**全部由输入推导**，不接受调用方直接塞数字；
//! 2. 与 `collector-core::budget` 的全局上限对账（[`derive_sizing`] 钳制并披露、
//!    [`reconcile_with_global`] 拒绝未钳制的值）；
//! 3. 产出影响评估（[`estimate_impact`]），因为 `JPA-05-001 §4.8` 明写高风险操作
//!    不得以「未评估」继续执行——预算算完，影响必须同时算完。
//!
//! # 钳制与拒绝的分工（不是重复劳动）
//!
//! [`derive_sizing`] 会**把用户要的速率钳到全局上限并留下 `clamped_from`**：这是
//! 「能跑，但跑得比你要求的少」，必须披露；[`reconcile_with_global`] 则针对**绕过了
//! 推导直接塞进来的预算**判红：这是「你不知道 global 上限是多少」，不能悄悄改数。
//! 只做后者会让合法请求被无理由拒掉，只做前者会让「绕过推导」变成静默通过。
//!
//! # 数值来源（`JPA-07-009 §6.4` 第二条：阈值来源必须写明）
//!
//! - 全局事件速率上限：引用 [`jpa_collector_core::budget::DEFAULT_MAX_EVENT_RATE_PER_SEC`]，
//!   本文件不重复写数字；
//! - 每条事件的字节数：[`EVENT_RECORD_BYTES`]，与 `crates/agent-jvmti/src/jvmti_agent.c`
//!   的 `struct probe_event` 定长槽位同源（该结构体的字段清单在下面逐项对齐）；
//! - 时长与速率：来自请求参数，不猜。

use jpa_collector_core::budget::OnlineBudget;
use jpa_domain::capability::SupportGrade;
use jpa_domain::diagnostic::{ImpactSeverity, ResourceBudget, TargetImpact};
use jpa_kernel::{ErrorKind, ExitCode, JpaError};

use super::super::probe::{SamplingStrategy, SelectionReport};
use crate::{DiagnosticError, SafetyElement, TraceError};

/// 一条方法事件在 agent 侧占的字节数。
///
/// **来源**：`crates/agent-jvmti/src/jvmti_agent.c` 的 `struct probe_event` 定长槽位，
/// 字段逐个为 `method_id(8) + thread_id(8) + timestamp_nanos(8) + depth(4) +
/// kind(2) + flags(2) + pad(2) + exception_tag(8)` = 42 字节，按 8 字节对齐补到 48，
/// 再按 cache line 友好取 64。**不得**为了少算产物而调小它：这是环形缓冲的真实占用。
pub const EVENT_RECORD_BYTES: usize = 64;

/// [`EVENT_RECORD_BYTES`] 的函数视图（用例与调用方复用同一处，不写两遍数字）。
#[must_use]
pub const fn event_record_bytes() -> usize {
    EVENT_RECORD_BYTES
}

/// 一次追踪的规模输入（只有请求方能给这三件事）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TraceSizing {
    /// 实际可追的方法数（来自选择器，不是用户声称的数量）
    pub methods: usize,
    /// 追踪时长（秒）
    pub duration_secs: u64,
    /// 已钳制后的事件速率上界（条/秒）
    pub max_events_per_sec: u64,
}

impl TraceSizing {
    /// 事件总量上界（速率 × 时长，饱和乘法）。
    #[must_use]
    pub fn event_ceiling(&self) -> u64 {
        self.max_events_per_sec.saturating_mul(self.duration_secs)
    }

    /// 产物字节上界（事件总量 × 每条字节数）。
    #[must_use]
    pub fn artifact_bytes(&self) -> u64 {
        self.event_ceiling()
            .saturating_mul(EVENT_RECORD_BYTES as u64)
    }
}

/// 折算结果：预算 + 钳制披露。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizingDisclosure {
    /// 最终生效的规模
    pub sizing: TraceSizing,
    /// 被全局上限钳制前的速率（`None` = 没钳过）
    pub clamped_from: Option<u64>,
}

impl SizingDisclosure {
    /// 是否发生过钳制（发生过就必须在报告与审计里写出来）。
    #[must_use]
    pub const fn was_clamped(&self) -> bool {
        self.clamped_from.is_some()
    }
}

/// 由选择结果 + 采样策略 + 全局预算折算规模。
///
/// 速率取值顺序（顺序即语义，换顺序会得到不同的数）：
/// 1. 策略自己声明的上界（`RATE_LIMITED { max_events_per_sec }`）；
/// 2. 没有声明（`Unspecified` / `CountSampled` / `All`）时取全局上限；
/// 3. 两者取小后仍超过全局上限的，钳到全局上限并留下 [`SizingDisclosure::clamped_from`]。
#[must_use]
pub fn derive_sizing(
    selection: &SelectionReport,
    sampling: SamplingStrategy,
    duration_secs: u64,
    global: &OnlineBudget,
) -> SizingDisclosure {
    let requested = sampling
        .rate_ceiling()
        .unwrap_or(global.max_event_rate_per_sec);
    let ceiling = global.max_event_rate_per_sec;
    let applied = requested.min(ceiling);
    SizingDisclosure {
        sizing: TraceSizing {
            // 方法数取选择器实际产出的条数：用户要 5 个、只能追 2 个时，预算按 2 个算
            // 才是真话（按 5 个算会低估开销，因为另外 3 个的装载动作仍会发生）。
            methods: selection.admitted.len() + selection.excluded(),
            duration_secs,
            max_events_per_sec: applied,
        },
        clamped_from: (requested > applied).then_some(requested),
    }
}

/// 折算成 `domain` 的六项预算上界。
#[must_use]
pub fn budget_for(sizing: &TraceSizing) -> ResourceBudget {
    // 采样间隔下界：速率换算成毫秒，至少 1ms（0 会被下游读成「不限频」）。
    let min_interval_ms = 1_000u64
        .checked_div(sizing.max_events_per_sec)
        .unwrap_or(1)
        .max(1);
    ResourceBudget {
        max_duration_ms: Some(sizing.duration_secs.saturating_mul(1_000)),
        min_interval_ms: Some(min_interval_ms),
        max_event_rate: Some(sizing.max_events_per_sec),
        max_artifact_bytes: Some(sizing.artifact_bytes()),
        max_artifact_count: Some(sizing.event_ceiling()),
        // 允许丢弃：在线采集的默认策略是「背压时丢点并计数」而不是拖垮目标 JVM
        // （与 `collector-core::budget` 的 `note_backpressure_drops` 同源——那边负责计数，
        // 这里负责声明许可）。设为 `Some(false)` 意味着必须排队或失败，那是离线导出的语义。
        allow_drop: Some(true),
    }
}

/// 生产环境的预算必须六项齐备。
///
/// `JPA-05-001 §4.8` 的「资源预算」要素在 dev 环境允许留空（由全局默认兜），但生产
/// 留空等于「按不知道的上限跑」，因此缺项直接判红（要素 [`SafetyElement::ResourceBudget`]，
/// 退出码 10）。
pub fn require_bounded(budget: &ResourceBudget, production: bool) -> Result<(), TraceError> {
    if !production {
        return Ok(());
    }
    let missing: Vec<&str> = [
        ("max_duration_ms", budget.max_duration_ms.is_some()),
        ("min_interval_ms", budget.min_interval_ms.is_some()),
        ("max_event_rate", budget.max_event_rate.is_some()),
        ("max_artifact_bytes", budget.max_artifact_bytes.is_some()),
        ("max_artifact_count", budget.max_artifact_count.is_some()),
        ("allow_drop", budget.allow_drop.is_some()),
    ]
    .into_iter()
    .filter(|(_, present)| !*present)
    .map(|(name, _)| name)
    .collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(DiagnosticError::refuse(
        SafetyElement::ResourceBudget,
        format!(
            "生产环境预算缺 {} 项上界（{}）：留空等于按不知道的上限跑，不得据此授权",
            missing.len(),
            missing.join(", ")
        ),
    )
    .into_error())
}

/// 采样策略本身在生产是否可接受。
///
/// `ALL` 是「每个调用都记一条」——热方法上这就是一台自造 DoS；`Unspecified` 则由
/// [`derive_sizing`] 兜到全局上限，但**必须**在计划里写明是兜底得来的，所以这里也拒。
pub fn require_bounded_sampling(
    sampling: SamplingStrategy,
    production: bool,
) -> Result<(), TraceError> {
    if !production || sampling.is_bounded() {
        return Ok(());
    }
    Err(DiagnosticError::refuse(
        SafetyElement::ResourceBudget,
        format!(
            "生产环境不接受 {} 采样：必须给出速率或抽样分母",
            match sampling {
                SamplingStrategy::All => "ALL",
                _ => "UNSPECIFIED",
            }
        ),
    )
    .into_error())
}

/// 与全局预算对账：拒绝**绕过 [`derive_sizing`] 直接塞进来**的超限速率。
///
/// 返回全局上限本身，方便调用方在错误消息里给出可比较的数字。
pub fn reconcile_with_global(
    budget: &ResourceBudget,
    global: &OnlineBudget,
) -> Result<u64, TraceError> {
    let ceiling = global.max_event_rate_per_sec;
    if let Some(requested) = budget.max_event_rate {
        if requested > ceiling {
            return Err(JpaError::with_kind(
                ErrorKind::ResourceExhausted,
                format!(
                    "请求的事件速率 {requested} 条/秒超过全局上限 {ceiling} 条/秒：请走 derive_sizing 钳制并接受降级，或在计划里另申请更高配额"
                ),
            )
            .with_exit_code(ExitCode::ResourceLimit)
            .with_diagnostic(crate::ELEMENT_DIAGNOSTIC_KEY, SafetyElement::ResourceBudget.label())
            .with_operation("diagnostics.planning.budget"));
        }
    }
    Ok(ceiling)
}

/// 由预算折算影响评估（八要素之一「影响评估」的数据源）。
///
/// `affected_threads` 刻意留 `None`：方法级探针作用于**所有**命中该方法的线程，
/// 具体条数取决于运行时调用分布，计划阶段没有可靠依据。写一个数字比留空更糟——
/// 后者会被读者当成测算结果（`JPA-07-009 §6.4` 第三条：不得用墙钟一类单一量承担结论）。
#[must_use]
pub fn estimate_impact(sizing: &TraceSizing, grade: SupportGrade) -> TargetImpact {
    TargetImpact {
        severity: match grade {
            // 装载本身要触发 retransform（安全点），方法追踪按 `ImpactSeverity` 的口径就是「高」。
            SupportGrade::Supported | SupportGrade::PartiallySupported => ImpactSeverity::High,
            // 全类无 -g：只能整类重写，停顿面更大。
            SupportGrade::Unsupported => ImpactSeverity::Severe,
            // 还没探测就下影响结论是伪造，落 UNKNOWN 由 policy 层拒（§4.8「未评估」那条禁令）。
            SupportGrade::NotDetected | SupportGrade::Unknown => ImpactSeverity::Unknown,
        },
        may_pause_target: Some(matches!(
            grade,
            SupportGrade::Supported | SupportGrade::PartiallySupported | SupportGrade::Unsupported
        )),
        affected_threads: None,
        estimated_bytes: Some(sizing.artifact_bytes()),
        estimated_duration_ms: Some(sizing.duration_secs.saturating_mul(1_000)),
        // 授权等级由 policy::authorization 在授权落地后回填，计划阶段留 None。
        authorized_risk_tier: None,
        notes: Some(format!(
            "按 {} 个方法、{} 条/秒、{} 秒、每条 {} 字节推导产物上界；受影响线程数不可估（取决于运行时调用分布），故留空而不是猜",
            sizing.methods,
            sizing.max_events_per_sec,
            sizing.duration_secs,
            EVENT_RECORD_BYTES
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::element_of;
    use crate::probe::SelectionReport;
    use jpa_domain::method::MethodIdentity;
    use std::time::Duration;

    fn selection(admitted: usize, excluded: usize) -> SelectionReport {
        let identity = MethodIdentity {
            class_identity: jpa_domain::class::ClassIdentity {
                jvm_instance_id: jpa_kernel::JvmInstanceId::parse(
                    "01a241da-44cf-71d8-a355-1ee70e81f7db",
                )
                .expect("固定 UUID"),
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
            unsupported: excluded,
            dropped_for_missing_descriptor: 0,
            dropped_for_inadmissible_identity: 0,
            notes: None,
        }
    }

    fn global(rate: u64) -> OnlineBudget {
        // 跨 crate 不能写 `..Default::default()`（handles / ledger / priority 是私有的），
        // 所以先取默认再改那个公开字段：语义完全等价。
        let mut budget = OnlineBudget::default();
        budget.max_event_rate_per_sec = rate;
        budget
    }

    #[test]
    fn every_budget_field_is_derived_not_typed_in() {
        let disclosure = derive_sizing(
            &selection(3, 0),
            SamplingStrategy::RateLimited {
                max_events_per_sec: 500,
            },
            60,
            &global(10_000),
        );
        assert!(!disclosure.was_clamped(), "{disclosure:?}");
        let budget = budget_for(&disclosure.sizing);
        assert_eq!(budget.max_duration_ms, Some(60_000));
        assert_eq!(budget.max_event_rate, Some(500));
        assert_eq!(budget.max_artifact_count, Some(500 * 60));
        assert_eq!(
            budget.max_artifact_bytes,
            Some(500 * 60 * EVENT_RECORD_BYTES as u64)
        );
        // 500 条/秒 ⇒ 2ms 一条。
        assert_eq!(budget.min_interval_ms, Some(2));
        assert_eq!(
            budget.allow_drop,
            Some(true),
            "在线采集默认丢点计数而不是拖垮目标"
        );
    }

    #[test]
    fn an_oversized_request_is_clamped_and_disclosed() {
        let disclosure = derive_sizing(
            &selection(1, 0),
            SamplingStrategy::RateLimited {
                max_events_per_sec: 99_000,
            },
            10,
            &global(10_000),
        );
        assert_eq!(disclosure.sizing.max_events_per_sec, 10_000);
        assert_eq!(disclosure.clamped_from, Some(99_000), "钳过就必须留下原值");
        assert!(disclosure.was_clamped());
    }

    #[test]
    fn method_count_counts_excluded_methods_because_the_load_still_happens() {
        // 用户要 5 个、只有 2 个能追：装载动作仍针对 5 个发生，预算按 5 算才是真话。
        let disclosure = derive_sizing(
            &selection(2, 3),
            SamplingStrategy::RateLimited {
                max_events_per_sec: 100,
            },
            30,
            &global(10_000),
        );
        assert_eq!(disclosure.sizing.methods, 5);
        assert_eq!(
            disclosure.sizing.max_events_per_sec, 100,
            "速率与能追的方法数无关：预算防的是事件洪，不是装载次数"
        );
    }

    #[test]
    fn a_production_budget_with_a_missing_bound_is_refused() {
        // 反证：只有正例的门禁等于没门禁（PD-25 族）。
        let hole = ResourceBudget {
            max_event_rate: Some(500),
            ..ResourceBudget::default()
        };
        let err = require_bounded(&hole, true).expect_err("生产环境缺项必须判红");
        assert_eq!(element_of(&err), SafetyElement::ResourceBudget);
        assert_eq!(err.kind(), ErrorKind::ResourceExhausted);
        assert_eq!(err.exit_code(), ExitCode::ResourceLimit);
        assert!(
            err.summary().contains("max_duration_ms"),
            "{}",
            err.summary()
        );
        assert!(
            require_bounded(&hole, false).is_ok(),
            "开发环境由全局默认兜"
        );
        assert!(require_bounded(
            &budget_for(&TraceSizing {
                methods: 1,
                duration_secs: 1,
                max_events_per_sec: 10,
            }),
            true
        )
        .is_ok());
    }

    #[test]
    fn unbounded_sampling_never_passes_on_a_production_target() {
        for strategy in [SamplingStrategy::All, SamplingStrategy::Unspecified] {
            let err = require_bounded_sampling(strategy, true)
                .expect_err("全量采样在热方法上等于自造 DoS");
            assert_eq!(
                element_of(&err),
                SafetyElement::ResourceBudget,
                "{strategy:?}"
            );
        }
        assert!(
            require_bounded_sampling(SamplingStrategy::CountSampled { every_n: 100 }, true).is_ok()
        );
        assert!(require_bounded_sampling(SamplingStrategy::All, false).is_ok());
    }

    #[test]
    fn a_rate_that_skipped_the_derivation_is_refused_not_silently_lowered() {
        let bypassed = ResourceBudget {
            max_event_rate: Some(50_000),
            ..ResourceBudget::default()
        };
        let err = reconcile_with_global(&bypassed, &global(10_000))
            .expect_err("绕过 derive_sizing 必须判红");
        assert_eq!(element_of(&err), SafetyElement::ResourceBudget);
        assert_eq!(err.exit_code(), ExitCode::ResourceLimit);
        assert_eq!(
            reconcile_with_global(
                &budget_for(&TraceSizing {
                    methods: 1,
                    duration_secs: 1,
                    max_events_per_sec: 10_000,
                }),
                &global(10_000)
            )
            .expect("钳制后的值正好卡在上限"),
            10_000
        );
    }

    #[test]
    fn the_impact_assessment_never_leaves_severity_unassessed_for_a_traced_target() {
        let sizing = TraceSizing {
            methods: 4,
            duration_secs: 60,
            max_events_per_sec: 500,
        };
        let impact = estimate_impact(&sizing, SupportGrade::Supported);
        assert_eq!(
            impact.severity,
            ImpactSeverity::High,
            "方法追踪按口径就是高"
        );
        assert_eq!(impact.may_pause_target, Some(true), "retransform 走安全点");
        assert_eq!(impact.estimated_bytes, Some(500 * 60 * 64));
        assert_eq!(impact.affected_threads, None, "不可估就留空，不猜一个数");
        assert!(impact
            .notes
            .as_ref()
            .is_some_and(|notes| notes.contains("不可估")));
        assert_eq!(
            estimate_impact(&sizing, SupportGrade::Unknown).severity,
            ImpactSeverity::Unknown,
            "没探测过就不许下影响结论"
        );
    }

    #[test]
    fn the_record_size_is_a_counted_field_list() {
        // 这条用例的作用：改常量时必须重新数一遍字段（防「为了让产物看起来小」调小它）。
        // 字段清单与 `crates/agent-jvmti/src/jvmti_agent.c` 的 `struct probe_event` 同源。
        let fields: [usize; 8] = [8, 8, 8, 4, 2, 2, 2, 8];
        let packed: usize = fields.iter().sum();
        assert_eq!(packed, 42, "字段本身变了，下面那条对齐推导就得重写");
        assert_eq!(event_record_bytes(), EVENT_RECORD_BYTES);
        assert!(
            EVENT_RECORD_BYTES >= packed.next_multiple_of(8),
            "定长槽位必须容得下按 8 字节补齐后的结构体"
        );
    }

    #[test]
    fn zero_rate_does_not_read_as_unlimited() {
        // 下游把 interval=0 读成「不限频」，所以这里必须给出 1ms 下界。
        let budget = budget_for(&TraceSizing {
            methods: 0,
            duration_secs: 0,
            max_events_per_sec: 0,
        });
        assert_eq!(budget.min_interval_ms, Some(1));
        assert_eq!(budget.max_artifact_count, Some(0));
        assert_eq!(budget.max_artifact_bytes, Some(0));
    }

    #[test]
    fn the_global_ceiling_is_reused_not_rewritten() {
        // 引用现成常量（JPA-07-009 §6.4：阈值来源必须写明且不得二处维护）。
        assert_eq!(
            OnlineBudget::default().max_event_rate_per_sec,
            jpa_collector_core::budget::DEFAULT_MAX_EVENT_RATE_PER_SEC
        );
        let _ = Duration::from_secs(1);
    }
}
