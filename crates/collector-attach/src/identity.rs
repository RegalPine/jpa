//! JVM 实例身份分量组、归并判定与 Attach 前的目标确认。
//!
//! 规范锚点：`JPA-ADR-003` D1（身份五分量）/ D2（启动时刻精度与四步归并）/ D5（存活期
//! 探测硬约束）/ D6（不确定原因分类）、`JPA-03-004 §3.4`（PID 可能被复用）、`§3.5`
//! （Attach 前六条目标确认）、`§5.5` 末句（「PID 必须经过二次身份验证，不能直接信任
//! 请求中的 PID」）。
//!
//! # 为什么身份分量组住在本 crate 而不是 `jpa-kernel` / `jpa-domain`
//!
//! ADR-003 D2 的原文是「归并判定固定为四步（实现参考 `poc-02` 的 `decide_reuse`，正式
//! 实现入 `jpa-kernel`/`jpa-domain`）」。本轮落在 `collector-attach` 的理由有三条，缺一
//! 就解释不了为什么不能搬上去：
//!
//! 1. 分量采集需要**进程级系统调用与外部命令**（`ps`、`jcmd`、未来的 `proc_pidinfo`），
//!    而 `jpa-kernel` 的定位是「无平台语义的值类型」、`jpa-domain` 是本体层；把
//!    `Command::new("ps")` 放进这两层会让它们的依赖面从「纯类型」变成「会 fork 进程」。
//! 2. `ProbeValue<T>` 与 `CapabilityProfile` 已经在 `domain::capability` 落地，本模块
//!    **复用**它们而不是另造一套七态——ADR-003 D3 的「不各模块自造枚举」在这里是硬要求。
//! 3. 计划 §Stage 5 把「身份分量组 + 多路枚举 + 不一致降级」整条交给 `discovery.rs`，
//!    归并判定是它的必要配套。
//!
//! 偏离 ADR 的落点登记为 **D-149**（「正式实现入 kernel/domain」与「计划 §Stage 5 交给
//! collector-attach」两处字面冲突，按计划执行 + ADR 走规范回写）。
//!
//! # 三条不能靠「顺手写一下」绕过的判定纪律
//!
//! 1. **`Timestamp::compare` 返回 `Comparable(Equal)` 不得读成「同一实例」**。两个实例
//!    落在同一毫秒时归一化值可以完全相等，而 ADR-003 D2 的四步里**没有**「毫秒相等 ⇒
//!    同一实例」这一支，且「跨会话时返回 SAME_INSTANCE」是**禁止分支**。因此本模块把
//!    `Equal` 显式映射成 `Indeterminate`，并由用例
//!    [`an_equal_millisecond_fingerprint_is_never_the_same_instance`] 钉住。
//! 2. **秒级来源不得单独作为区分依据**：`ps -o lstart` 相同必须判 `Indeterminate`
//!    （POC-02 实测：两个存活实例的 `lstart` 字符串完全相同）。
//! 3. **「不可得」与「未探测」是两件事**：`host_id` 一侧不可得时**不得**判
//!    `DifferentInstance`——那等于凭空断言两台机器不同；此时只能靠 PID 与启动时刻继续
//!    往下走，走不动就 `Indeterminate`。

use jpa_domain::capability::{CapabilityState, ProbeValue, SupportGrade, UnavailableReason};
use jpa_kernel::{ClockDomainId, CompareOutcome, Duration, RawUnit, TimeScale, Timestamp};

/// 身份分量组（ADR-003 D1 的 `JvmInstanceIdentity` + D2 的精度元数据）。
///
/// PID 只是**定位句柄**：任何持久化记录、事件、DTO 引用实例时都必须用
/// `jvm_instance_id`，不得把 PID 写进主键或跨时刻引用（ADR-003 D1 第二条）。
#[derive(Debug, Clone, PartialEq)]
pub struct IdentityComponents {
    /// 观测 PID（仅定位句柄）
    pub pid: u32,
    /// 宿主标识（macOS = IOPlatformUUID；Linux 通常 `/etc/machine-id`）
    pub host_id: ProbeValue<String>,
    /// 秒级启动时刻（`ps -o lstart` 原文）。**精度只到 1 s**，同秒启动的两个实例字符串
    /// 完全相同，因此它只能用来「证伪同一性」，不能用来「证实同一性」。
    pub process_start_second: ProbeValue<String>,
    /// 毫秒级启动时刻（`jcmd <pid> VM.uptime` 反推）。`uncertainty` 必须是 jcmd 的往返
    /// 半宽——该值**只是指纹分量**，不可用于毫秒级事件排序（ADR-003 D2）。
    pub process_start_precise: ProbeValue<Timestamp>,
    /// 可执行路径
    pub executable: ProbeValue<String>,
    /// 命令行摘要（摘要而非全文：全文可能含凭据，且进日志会顶穿脱敏面）
    pub command_line_digest: ProbeValue<String>,
    /// JVM 版本串
    pub jvm_version: ProbeValue<String>,
    /// PID namespace（Linux ns inode；其它平台结构性不可得）
    pub pid_namespace: ProbeValue<String>,
    /// 探测会话号：同一会话内的两次观测才允许判 `SameInstance`
    pub probe_session: u64,
    /// 是否在进程**存活期间**探测（ADR-003 D5 硬约束）
    pub probed_while_alive: bool,
}

/// 身份分量组的构造错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityError {
    /// ADR-003 D5：身份必须在进程存活期间采集；对已退出进程**不得回溯重建身份**，
    /// 只允许按落盘记录回查。
    ProbedAfterExit,
    /// 除 PID 外没有任何可参与区分的分量——这样的「身份」等价于 PID-only，
    /// 而 PID-only 已被 POC-02 实测证伪（同 PID 碰撞 = 是）。
    NoDistinguishingComponent,
}

impl std::fmt::Display for IdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProbedAfterExit => {
                f.write_str("身份必须在进程存活期间采集；已退出进程不得回溯重建（ADR-003 D5）")
            }
            Self::NoDistinguishingComponent => {
                f.write_str("除 PID 外没有任何可参与区分的分量，等价于被证伪的 PID-only 身份")
            }
        }
    }
}

impl std::error::Error for IdentityError {}

impl IdentityComponents {
    /// 实际可参与区分的分量个数（POC-02 的 `identity_components`；实测 A/C=5、B=4，
    /// 最少 4 ≥ 3）。
    #[must_use]
    pub fn distinguishing_components(&self) -> usize {
        [
            self.host_id.is_available(),
            self.process_start_second.is_available(),
            self.process_start_precise.is_available(),
            self.executable.is_available(),
            self.command_line_digest.is_available(),
            self.jvm_version.is_available(),
            self.pid_namespace.is_available(),
        ]
        .iter()
        .filter(|available| **available)
        .count()
    }

    /// 身份指纹：全部可参与区分的分量一起比较。
    ///
    /// `pid_namespace` 一并纳入——容器内外 PID 相同但 namespace 不同时必须判为不同实例
    /// （POC-02 §5.4 第 5 项）；本平台取不到 namespace 时保留其状态，**不假装它参与了
    /// 区分**。
    #[must_use]
    pub fn fingerprint(&self) -> String {
        let render = |probe: &ProbeValue<String>| {
            probe
                .value
                .clone()
                .unwrap_or_else(|| format!("<{}>", probe.state.label()))
        };
        format!(
            "host={}|pid={}|start={}|precise={}|exe={}|cmd={}|ver={}|pidns={}",
            render(&self.host_id),
            self.pid,
            render(&self.process_start_second),
            self.process_start_precise
                .value
                .as_ref()
                .and_then(|ts| ts.normalized_value)
                .map(|ns| ns.to_string())
                .unwrap_or_else(|| format!("<{}>", self.process_start_precise.state.label())),
            render(&self.executable),
            render(&self.command_line_digest),
            render(&self.jvm_version),
            render(&self.pid_namespace),
        )
    }

    /// 反例模型：仅用 PID 作身份，用来量化「只靠 PID 会错得多厉害」。
    #[must_use]
    pub fn pid_only_key(&self) -> String {
        self.pid.to_string()
    }

    /// 落盘前的合法性校验（ADR-003 D5 + POC-02 的「最少 4 ≥ 3」下限）。
    ///
    /// 这不是防御性检查：POC-02 实测「已退出短命实例的启动时刻为空」，而旧版正是等
    /// 进程退出后才回读，导致 8/8 轮启动时间全空——把这条约束做成构造期错误，比做成
    /// 注释可靠。
    pub fn validate(&self) -> Result<(), IdentityError> {
        if !self.probed_while_alive {
            return Err(IdentityError::ProbedAfterExit);
        }
        if self.distinguishing_components() == 0 {
            return Err(IdentityError::NoDistinguishingComponent);
        }
        Ok(())
    }
}

/// 归并判定三态（ADR-003 D2 四步的输出）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReuseDecision {
    /// 同一实例（**只允许在同一探测会话内**产出）
    SameInstance,
    /// 不同实例
    DifferentInstance,
    /// 不可确定：必须**保持为两个独立实例**，禁止默认归并
    Indeterminate,
}

impl ReuseDecision {
    /// 规范标签（POC-02 的 `ReuseDecision::label`，报告与日志直接引用）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SameInstance => "SAME_INSTANCE",
            Self::DifferentInstance => "DIFFERENT_INSTANCE",
            Self::Indeterminate => "INDETERMINATE",
        }
    }

    /// 是否允许把两次观测当作同一实例。
    #[must_use]
    pub const fn allows_merge(self) -> bool {
        matches!(self, Self::SameInstance)
    }
}

/// 四步归并判定（ADR-003 D2）。
///
/// 逐条对应规范原文：
///
/// ```text
/// 1. 同一探测会话内                      → SAME_INSTANCE
/// 2. host_id 不同或 pid 不同              → DIFFERENT_INSTANCE
/// 3. pid 相同、秒级启动时刻不同            → DIFFERENT_INSTANCE
/// 4. pid 相同、秒级相同：
///      毫秒证据缺失                      → INDETERMINATE
///      |Δms| > 不确定半宽                → DIFFERENT_INSTANCE
///      |Δms| ≤ 不确定半宽               → INDETERMINATE（保持为两个独立实例）
/// 禁止分支：跨会话时返回 SAME_INSTANCE（即「不确定则默认归并」）
/// ```
///
/// 三处必须写清楚的口径（本模块的裁定，登记为 **D-150**）：
///
/// - **第 1 步要同时满足「同会话 + 同 PID + 同 host」**。规范字面只写「同一探测会话内」，
///   但同一会话里两个不同 PID 的记录显然是两个进程；若不带上 PID，第 2 步的「pid 不同
///   → DIFFERENT」永远不可达，四步就自相矛盾。
/// - **`host_id` 只有「两侧都可用且不相等」才判不同**。一侧不可得时判不同等于凭空断言
///   两台机器不同——那是猜测，不是判定。
/// - **秒级缺失时直接 `Indeterminate`**。第 3/4 步都以「秒级相同」为前提，秒级拿不到就
///   进不去这两步；此时**不**退而用毫秒去证伪，因为那会把「lstart 探针失败」伪装成
///   「毫秒证据充分」。
#[must_use]
pub fn decide_reuse(left: &IdentityComponents, right: &IdentityComponents) -> ReuseDecision {
    // 第 1 步：同一探测会话内（+ 同 PID + 同 host，见模块头第 1 条口径）。
    if left.probe_session == right.probe_session
        && left.pid == right.pid
        && same_available_value(&left.host_id, &right.host_id)
    {
        return ReuseDecision::SameInstance;
    }

    // 第 2 步：host_id 不同或 pid 不同。
    if left.pid != right.pid {
        return ReuseDecision::DifferentInstance;
    }
    if both_available_and_differ(&left.host_id, &right.host_id) {
        return ReuseDecision::DifferentInstance;
    }

    // 第 3 步：pid 相同、秒级启动时刻不同。
    let (Some(left_second), Some(right_second)) = (
        left.process_start_second.value.as_ref(),
        right.process_start_second.value.as_ref(),
    ) else {
        // 秒级缺失：进不去第 3/4 步 ⇒ 不可确定（见模块头第 3 条口径）。
        return ReuseDecision::Indeterminate;
    };
    if left_second != right_second {
        return ReuseDecision::DifferentInstance;
    }

    // 第 4 步：pid 相同、秒级相同。
    let (Some(left_precise), Some(right_precise)) = (
        left.process_start_precise.value.as_ref(),
        right.process_start_precise.value.as_ref(),
    ) else {
        return ReuseDecision::Indeterminate;
    };

    match left_precise.compare(right_precise, None) {
        // 数值完全相等**不是**同一实例：两个实例可以落在同一毫秒，而跨会话 SAME 是禁止
        // 分支。`Timestamp::compare` 在 diff == 0 时按 JPA-02-011 §5.4 必判 `Equal`，
        // 那是「两个时间值相等」而不是「两个进程是同一个」——本模块必须显式改判。
        CompareOutcome::Comparable(std::cmp::Ordering::Equal) => ReuseDecision::Indeterminate,
        // |Δ| > 两侧不确定度之和 ⇒ 超出半宽，可判不同。
        CompareOutcome::Comparable(_) | CompareOutcome::ComparableViaMapping(_) => {
            ReuseDecision::DifferentInstance
        }
        // 不可确定（未归一化 / 尺度未知 / 不确定区间重叠 / 无时钟映射）。
        CompareOutcome::Indeterminate(_) => ReuseDecision::Indeterminate,
    }
}

/// 两侧都可用且值相等。
fn same_available_value(left: &ProbeValue<String>, right: &ProbeValue<String>) -> bool {
    match (left.value.as_ref(), right.value.as_ref()) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// 两侧都可用且值**不相等**（一侧不可得时返回 `false`：不得凭空判不同）。
fn both_available_and_differ(left: &ProbeValue<String>, right: &ProbeValue<String>) -> bool {
    match (left.value.as_ref(), right.value.as_ref()) {
        (Some(a), Some(b)) => a != b,
        _ => false,
    }
}

/// Attach 前的目标确认六条（`JPA-03-004 §3.5`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetCheck {
    /// 1. 目标进程仍然存在
    ProcessAlive,
    /// 2. 目标进程身份未变化
    IdentityUnchanged,
    /// 3. 目标进程具备 JVM 特征
    JvmCharacteristic,
    /// 4. 目标 JVM 与用户选择的目标一致
    MatchesSelection,
    /// 5. 当前用户具备访问权限
    AccessPermitted,
    /// 6. 目标 JVM 支持所需操作
    OperationSupported,
}

impl TargetCheck {
    /// 全部六条（§3.5 的编号顺序，不得重排）。
    pub const ALL: [TargetCheck; 6] = [
        TargetCheck::ProcessAlive,
        TargetCheck::IdentityUnchanged,
        TargetCheck::JvmCharacteristic,
        TargetCheck::MatchesSelection,
        TargetCheck::AccessPermitted,
        TargetCheck::OperationSupported,
    ];

    /// 规范标签（报告逐条引用）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ProcessAlive => "目标进程仍然存在",
            Self::IdentityUnchanged => "目标进程身份未变化",
            Self::JvmCharacteristic => "目标进程具备 JVM 特征",
            Self::MatchesSelection => "目标 JVM 与用户选择的目标一致",
            Self::AccessPermitted => "当前用户具备访问权限",
            Self::OperationSupported => "目标 JVM 支持所需操作",
        }
    }
}

/// 单条确认的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    /// 通过（附证据）
    Pass(String),
    /// 不通过（附可行动的原因）
    Fail(String),
    /// 无法判定（附为什么判不了；**不得**当成通过）
    Unknown(String),
}

impl CheckOutcome {
    /// 是否通过。
    #[must_use]
    pub const fn is_pass(&self) -> bool {
        matches!(self, Self::Pass(_))
    }
}

/// 访问权限结论。
///
/// 三态而不是布尔：`Denied` 必须**真拿到过 `EACCES`**，`Unknown` 表示本轮没实测。
/// ADR-003 D6 的原话是「跨用户 attach 本轮未实测，若写成 `PERMISSION_DENIED` 就是凭空
/// 猜权限」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessVerdict {
    /// 允许（附证据）
    Permitted(String),
    /// 拒绝（附真实错误码，如 `EACCES`）
    Denied(String),
    /// 未实测 / 判不了
    Unknown(String),
}

/// 目标确认的输入事实。
#[derive(Debug, Clone)]
pub struct TargetFacts<'a> {
    /// 本次重新观测到的分量组（**二次身份验证**的「二次」）
    pub observed: &'a IdentityComponents,
    /// 目标进程是否仍然存在
    pub process_alive: bool,
    /// 是否具备 JVM 特征（§3.3：不能仅凭进程名含 `java`）
    pub jvm_candidate: bool,
    /// JVM 特征的证据串
    pub jvm_candidate_evidence: String,
    /// 与用户选择的目标是否一致
    pub selection_matches: bool,
    /// 访问权限
    pub access: AccessVerdict,
    /// 所需操作的支持度；`None` = 该操作未被探测（不得当成支持）
    pub operation_support: Option<SupportGrade>,
    /// 所需操作名（进披露串）
    pub operation_name: String,
}

/// 目标确认的总结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmationVerdict {
    /// 六条全通过，可以 Attach
    Confirmed,
    /// 明确不通过（附可行动原因）
    Rejected(String),
    /// 身份无法可靠确认 ⇒ **要求用户重新选择目标**，而不是自动执行（§3.5 末句）
    NeedsUserReselect(String),
}

/// 目标确认结果（六条逐条 + 总结论）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetConfirmation {
    /// 逐条结论，顺序与 [`TargetCheck::ALL`] 一致
    pub checks: Vec<(TargetCheck, CheckOutcome)>,
    /// 总结论
    pub verdict: ConfirmationVerdict,
}

impl TargetConfirmation {
    /// 某条的结论。
    #[must_use]
    pub fn outcome(&self, check: TargetCheck) -> Option<&CheckOutcome> {
        self.checks
            .iter()
            .find(|(kind, _)| *kind == check)
            .map(|(_, outcome)| outcome)
    }
}

/// 执行 §3.5 的六条确认。
///
/// 「二次身份验证」在这里落地：调用方**不得**把请求里的 PID 直接交给 Attach，必须先
/// 重新采一次分量组（[`TargetFacts::observed`]）并与登记时的分量组比对
/// （`JPA-03-004 §5.5` 末句）。
#[must_use]
pub fn confirm_target(
    expected: &IdentityComponents,
    facts: &TargetFacts<'_>,
) -> TargetConfirmation {
    let mut checks: Vec<(TargetCheck, CheckOutcome)> = Vec::with_capacity(TargetCheck::ALL.len());

    // 1. 目标进程仍然存在。
    checks.push((
        TargetCheck::ProcessAlive,
        if facts.process_alive {
            CheckOutcome::Pass(format!("pid={} 仍在进程表内", facts.observed.pid))
        } else {
            CheckOutcome::Fail(format!("pid={} 已不存在", facts.observed.pid))
        },
    ));

    // 2. 目标进程身份未变化。
    let reuse = decide_reuse(expected, facts.observed);
    checks.push((
        TargetCheck::IdentityUnchanged,
        match reuse {
            ReuseDecision::SameInstance => CheckOutcome::Pass(format!(
                "同会话二次观测指纹一致：{}",
                facts.observed.fingerprint()
            )),
            ReuseDecision::DifferentInstance => CheckOutcome::Fail(format!(
                "PID 复用或实例已重启：期望 {} / 观测 {}",
                expected.fingerprint(),
                facts.observed.fingerprint()
            )),
            ReuseDecision::Indeterminate => CheckOutcome::Unknown(format!(
                "身份不可确定（{}）：期望 {} / 观测 {}",
                reuse.label(),
                expected.fingerprint(),
                facts.observed.fingerprint()
            )),
        },
    ));

    // 3. 目标进程具备 JVM 特征。
    checks.push((
        TargetCheck::JvmCharacteristic,
        if facts.jvm_candidate {
            CheckOutcome::Pass(facts.jvm_candidate_evidence.clone())
        } else {
            CheckOutcome::Fail(format!(
                "不具备 JVM 特征（§3.3：不得仅凭进程名含 java）：{}",
                facts.jvm_candidate_evidence
            ))
        },
    ));

    // 4. 与用户选择的目标一致。
    checks.push((
        TargetCheck::MatchesSelection,
        if facts.selection_matches {
            CheckOutcome::Pass("与用户选择的目标一致".to_string())
        } else {
            CheckOutcome::Fail("与用户选择的目标不一致".to_string())
        },
    ));

    // 5. 当前用户具备访问权限。
    checks.push((
        TargetCheck::AccessPermitted,
        match &facts.access {
            AccessVerdict::Permitted(evidence) => CheckOutcome::Pass(evidence.clone()),
            AccessVerdict::Denied(evidence) => {
                CheckOutcome::Fail(format!("权限不足（真实错误）：{evidence}"))
            }
            AccessVerdict::Unknown(why) => {
                CheckOutcome::Unknown(format!("权限未实测，不得猜成拒绝或允许：{why}"))
            }
        },
    ));

    // 6. 目标 JVM 支持所需操作。
    checks.push((
        TargetCheck::OperationSupported,
        match facts.operation_support {
            Some(SupportGrade::Supported) => {
                CheckOutcome::Pass(format!("{} 支持", facts.operation_name))
            }
            Some(SupportGrade::PartiallySupported) => CheckOutcome::Pass(format!(
                "{} 部分支持（降级面必须披露）",
                facts.operation_name
            )),
            Some(grade) => CheckOutcome::Fail(format!(
                "{} 不可用（{}）",
                facts.operation_name,
                grade.label()
            )),
            None => CheckOutcome::Unknown(format!(
                "{} 未被探测：档案缺项不等于不支持，也不等于支持",
                facts.operation_name
            )),
        },
    ));

    let verdict = summarize(&checks);
    TargetConfirmation { checks, verdict }
}

/// 总结论：先看有没有明确失败，再看有没有判不了的。
///
/// 顺序不能反：身份判不了时**必须**要求用户重新选择（§3.5 末句），而不是让它被别的
/// 失败项盖掉——「身份不确定」与「权限不足」要给用户两条不同的行动。
fn summarize(checks: &[(TargetCheck, CheckOutcome)]) -> ConfirmationVerdict {
    let failed: Vec<&(TargetCheck, CheckOutcome)> = checks
        .iter()
        .filter(|(_, outcome)| matches!(outcome, CheckOutcome::Fail(_)))
        .collect();
    if !failed.is_empty() {
        let detail = failed
            .iter()
            .map(|(kind, outcome)| match outcome {
                CheckOutcome::Fail(why) => format!("{}：{why}", kind.label()),
                _ => unreachable!("已按 Fail 过滤"),
            })
            .collect::<Vec<_>>()
            .join("；");
        return ConfirmationVerdict::Rejected(detail);
    }

    let unknown: Vec<&(TargetCheck, CheckOutcome)> = checks
        .iter()
        .filter(|(_, outcome)| matches!(outcome, CheckOutcome::Unknown(_)))
        .collect();
    if !unknown.is_empty() {
        let detail = unknown
            .iter()
            .map(|(kind, outcome)| match outcome {
                CheckOutcome::Unknown(why) => format!("{}：{why}", kind.label()),
                _ => unreachable!("已按 Unknown 过滤"),
            })
            .collect::<Vec<_>>()
            .join("；");
        return ConfirmationVerdict::NeedsUserReselect(detail);
    }

    ConfirmationVerdict::Confirmed
}

/// 由 `jcmd <pid> VM.uptime` 反推的毫秒级启动时刻构造 `Timestamp`。
///
/// `roundtrip_ms` 是 jcmd 的往返耗时：ADR-003 D2 明确「误差半宽即 jcmd 往返耗时（实测
/// 83–119 ms）」，因此它必须写进 `uncertainty`，否则下游会把百毫秒级误差当成精确值。
#[must_use]
pub fn precise_start_timestamp(epoch_ms: i64, roundtrip_ms: i64) -> Timestamp {
    let mut ts = Timestamp::from_raw(
        epoch_ms,
        RawUnit::Millisecond,
        ClockDomainId::host_wall_clock(),
        TimeScale::UnixTime,
    );
    ts.uncertainty = Duration::from_millis(roundtrip_ms.max(0)).unwrap_or(Duration::ZERO);
    ts
}

/// 秒级启动时刻的 `ProbeValue`（`ps -o lstart` 原文）。
///
/// 刻意**不**归一化成 `Timestamp`：`lstart` 是本地化字符串，强行解析会在非 C locale
/// 下静默失败；而它的唯一用途是「秒级字符串是否相同」这一证伪判定。
#[must_use]
pub fn second_level_start(text: String, method: &str) -> ProbeValue<String> {
    ProbeValue::new(
        text,
        CapabilityState::Verified,
        method,
        "ps -o lstart 精度只到 1 s：同秒启动的两个实例字符串完全相同，只能证伪不能证实",
    )
}

/// 未探测的分量（与「探测后不可得」严格区分，ADR-003 D3 最后一条）。
#[must_use]
pub fn unprobed_component(method: &str) -> ProbeValue<String> {
    ProbeValue::unprobed(method)
}

/// 探测后不可得的分量（必须带原因）。
#[must_use]
pub fn unavailable_component(
    reason: UnavailableReason,
    method: &str,
    evidence: &str,
) -> ProbeValue<String> {
    ProbeValue::absent(CapabilityState::Unavailable, reason, method, evidence)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "IOPlatformUUID-0000";

    fn verified(value: &str) -> ProbeValue<String> {
        ProbeValue::new(
            value.to_string(),
            CapabilityState::Verified,
            "test",
            "测试夹具",
        )
    }

    fn precise(epoch_ms: i64, half_width_ms: i64) -> ProbeValue<Timestamp> {
        ProbeValue::new(
            precise_start_timestamp(epoch_ms, half_width_ms),
            CapabilityState::Observed,
            "jcmd <pid> VM.uptime",
            "now - uptime 反推",
        )
    }

    /// 基线分量组：秒级相同、毫秒级由参数给。
    fn components(pid: u32, session: u64, precise_ms: Option<(i64, i64)>) -> IdentityComponents {
        IdentityComponents {
            pid,
            host_id: verified(HOST),
            process_start_second: verified("Sun Nov 29 07:34:16 2026"),
            process_start_precise: match precise_ms {
                Some((ms, half)) => precise(ms, half),
                None => ProbeValue::unprobed("jcmd <pid> VM.uptime"),
            },
            executable: verified("/usr/bin/java"),
            command_line_digest: verified("sha256:aaaa"),
            jvm_version: verified("21.0.2"),
            pid_namespace: unavailable_component(
                UnavailableReason::NotSupportedOnPlatform,
                "getpidnamespace",
                "macOS 无 PID namespace",
            ),
            probe_session: session,
            probed_while_alive: true,
        }
    }

    #[test]
    fn the_same_session_and_pid_is_the_same_instance() {
        let a = components(4242, 7, Some((1_795_908_856_793, 119)));
        let b = components(4242, 7, Some((1_795_908_856_831, 119)));
        assert_eq!(decide_reuse(&a, &b), ReuseDecision::SameInstance);
        assert!(decide_reuse(&a, &b).allows_merge());
    }

    #[test]
    fn a_different_pid_is_never_the_same_instance_even_in_one_session() {
        // 规范第 1 步字面只写「同一探测会话内」；不带上 PID 就会让第 2 步永远不可达。
        let a = components(4242, 7, Some((1_795_908_856_793, 119)));
        let b = components(4243, 7, Some((1_795_908_856_793, 119)));
        assert_eq!(decide_reuse(&a, &b), ReuseDecision::DifferentInstance);
    }

    #[test]
    fn a_reused_pid_across_sessions_is_never_merged() {
        // 禁止分支：跨会话时返回 SAME_INSTANCE。
        let a = components(4242, 7, Some((1_795_908_856_793, 119)));
        let b = components(4242, 8, Some((1_795_908_856_793, 119)));
        assert_ne!(decide_reuse(&a, &b), ReuseDecision::SameInstance);
        assert!(!decide_reuse(&a, &b).allows_merge());
    }

    #[test]
    fn a_different_host_is_a_different_instance() {
        let a = components(4242, 7, Some((1_795_908_856_793, 119)));
        let mut b = components(4242, 8, Some((1_795_908_856_793, 119)));
        b.host_id = verified("IOPlatformUUID-ffff");
        assert_eq!(decide_reuse(&a, &b), ReuseDecision::DifferentInstance);
    }

    #[test]
    fn an_unavailable_host_id_must_not_be_read_as_a_different_host() {
        // 一侧不可得时判不同 = 凭空断言两台机器不同。
        let a = components(4242, 7, Some((1_795_908_856_793, 119)));
        let mut b = components(4242, 8, Some((1_795_908_856_793, 119)));
        b.host_id = unavailable_component(
            UnavailableReason::ProbeFailed,
            "ioreg -rd1 -c IOPlatformExpertDevice",
            "探针失败",
        );
        // 落到第 4 步：秒级相同 + 毫秒 Δ=0 ⇒ Indeterminate（不是 DIFFERENT）。
        assert_eq!(decide_reuse(&a, &b), ReuseDecision::Indeterminate);
    }

    #[test]
    fn a_different_second_level_start_is_a_different_instance() {
        let a = components(4242, 7, None);
        let mut b = components(4242, 8, None);
        b.process_start_second = verified("Sun Nov 29 07:34:17 2026");
        assert_eq!(decide_reuse(&a, &b), ReuseDecision::DifferentInstance);
    }

    #[test]
    fn a_missing_second_level_start_is_indeterminate_not_a_guess() {
        let a = components(4242, 7, Some((1_795_908_856_793, 119)));
        let mut b = components(4242, 8, Some((1_795_908_856_793, 119)));
        b.process_start_second = unavailable_component(
            UnavailableReason::ProbeFailed,
            "ps -o lstart= -p <pid>",
            "进程已退出",
        );
        assert_eq!(decide_reuse(&a, &b), ReuseDecision::Indeterminate);
    }

    #[test]
    fn a_missing_millisecond_evidence_is_indeterminate() {
        // POC-02 实测：两个存活实例的 lstart 完全相同，毫秒缺失时必须保持为两个实例。
        let a = components(4242, 7, None);
        let b = components(4242, 8, None);
        assert_eq!(decide_reuse(&a, &b), ReuseDecision::Indeterminate);
    }

    #[test]
    fn a_gap_beyond_the_half_width_is_a_different_instance() {
        // POC-02 实测相邻启动间隔 610–623 ms，7/7 对超出半宽 ⇒ 可判 DIFFERENT。
        let a = components(4242, 7, Some((1_795_908_856_793, 119)));
        let b = components(4242, 8, Some((1_795_908_856_793 + 620, 119)));
        assert_eq!(decide_reuse(&a, &b), ReuseDecision::DifferentInstance);
    }

    #[test]
    fn a_gap_inside_the_half_width_stays_two_instances() {
        // POC-02 实测同秒实例 Δ=38 ms < 半宽 119 ms ⇒ 不可确定。
        let a = components(4242, 7, Some((1_795_908_856_793, 119)));
        let b = components(4242, 8, Some((1_795_908_856_831, 119)));
        assert_eq!(decide_reuse(&a, &b), ReuseDecision::Indeterminate);
    }

    #[test]
    fn an_equal_millisecond_fingerprint_is_never_the_same_instance() {
        // `Timestamp::compare` 在 diff == 0 时必判 Comparable(Equal)（JPA-02-011 §5.4），
        // 但那说的是「两个时间值相等」，不是「两个进程是同一个」。跨会话 SAME 是禁止分支。
        let a = components(4242, 7, Some((1_795_908_856_793, 119)));
        let b = components(4242, 8, Some((1_795_908_856_793, 119)));
        let outcome = a
            .process_start_precise
            .value
            .as_ref()
            .expect("夹具带毫秒分量")
            .compare(
                b.process_start_precise
                    .value
                    .as_ref()
                    .expect("夹具带毫秒分量"),
                None,
            );
        assert!(
            matches!(
                outcome,
                CompareOutcome::Comparable(std::cmp::Ordering::Equal)
            ),
            "前提：kernel 对相等值必判 Equal，本用例才有意义；实得 {outcome:?}"
        );
        assert_eq!(decide_reuse(&a, &b), ReuseDecision::Indeterminate);
        assert!(!decide_reuse(&a, &b).allows_merge());
    }

    #[test]
    fn an_identity_probed_after_exit_is_rejected() {
        let mut a = components(4242, 7, Some((1_795_908_856_793, 119)));
        a.probed_while_alive = false;
        assert_eq!(a.validate(), Err(IdentityError::ProbedAfterExit));
    }

    #[test]
    fn a_pid_only_identity_is_rejected() {
        let a = IdentityComponents {
            pid: 4242,
            host_id: unprobed_component("ioreg"),
            process_start_second: unprobed_component("ps -o lstart"),
            process_start_precise: ProbeValue::unprobed("jcmd VM.uptime"),
            executable: unprobed_component("proc_pidpath"),
            command_line_digest: unprobed_component("ps -o args"),
            jvm_version: unprobed_component("jcmd VM.version"),
            pid_namespace: unprobed_component("getpidnamespace"),
            probe_session: 7,
            probed_while_alive: true,
        };
        assert_eq!(a.distinguishing_components(), 0);
        assert_eq!(a.validate(), Err(IdentityError::NoDistinguishingComponent));
        // PID-only 键就是 PID 本身——这正是 POC-02 用来量化「只靠 PID 会错得多厉害」的模型。
        assert_eq!(a.pid_only_key(), "4242");
    }

    #[test]
    fn the_fingerprint_never_fakes_a_component_it_did_not_probe() {
        let mut a = components(4242, 7, Some((1_795_908_856_793, 119)));
        a.pid_namespace = unprobed_component("getpidnamespace");
        let text = a.fingerprint();
        assert!(
            text.contains("pidns=<"),
            "未探测分量必须显式标出状态而不是留空：{text}"
        );
        assert!(text.contains("host=IOPlatformUUID-0000"));
    }

    // ── §3.5 六条目标确认 ────────────────────────────────────────────────

    fn facts<'a>(observed: &'a IdentityComponents) -> TargetFacts<'a> {
        TargetFacts {
            observed,
            process_alive: true,
            jvm_candidate: true,
            jvm_candidate_evidence: "jcmd VM.version 返回 21.0.2".to_string(),
            selection_matches: true,
            access: AccessVerdict::Permitted("同 uid，attach 成功".to_string()),
            operation_support: Some(SupportGrade::Supported),
            operation_name: "Thread.print".to_string(),
        }
    }

    #[test]
    fn all_six_checks_passing_confirms_the_target() {
        let expected = components(4242, 7, Some((1_795_908_856_793, 119)));
        let observed = components(4242, 7, Some((1_795_908_856_793, 119)));
        let confirmation = confirm_target(&expected, &facts(&observed));
        assert_eq!(confirmation.checks.len(), TargetCheck::ALL.len());
        assert_eq!(confirmation.verdict, ConfirmationVerdict::Confirmed);
        for (kind, outcome) in &confirmation.checks {
            assert!(outcome.is_pass(), "{} 未通过：{outcome:?}", kind.label());
        }
    }

    #[test]
    fn a_reused_pid_is_rejected_before_attach() {
        let expected = components(4242, 7, Some((1_795_908_856_793, 119)));
        let observed = components(4242, 9, Some((1_795_908_856_793 + 620, 119)));
        let confirmation = confirm_target(&expected, &facts(&observed));
        assert!(matches!(
            confirmation.verdict,
            ConfirmationVerdict::Rejected(_)
        ));
        assert!(matches!(
            confirmation.outcome(TargetCheck::IdentityUnchanged),
            Some(CheckOutcome::Fail(_))
        ));
    }

    #[test]
    fn an_indeterminate_identity_asks_the_user_to_reselect() {
        // §3.5 末句：身份无法可靠确认时应要求用户重新选择，而不是自动执行。
        let expected = components(4242, 7, Some((1_795_908_856_793, 119)));
        let observed = components(4242, 9, None);
        let confirmation = confirm_target(&expected, &facts(&observed));
        assert!(
            matches!(
                confirmation.verdict,
                ConfirmationVerdict::NeedsUserReselect(_)
            ),
            "实得 {:?}",
            confirmation.verdict
        );
    }

    #[test]
    fn an_unprobed_operation_is_unknown_not_supported() {
        let expected = components(4242, 7, Some((1_795_908_856_793, 119)));
        let observed = components(4242, 7, Some((1_795_908_856_793, 119)));
        let mut f = facts(&observed);
        f.operation_support = None;
        let confirmation = confirm_target(&expected, &f);
        assert!(matches!(
            confirmation.outcome(TargetCheck::OperationSupported),
            Some(CheckOutcome::Unknown(_))
        ));
        assert!(matches!(
            confirmation.verdict,
            ConfirmationVerdict::NeedsUserReselect(_)
        ));
    }

    #[test]
    fn an_untested_permission_is_never_read_as_denied() {
        let expected = components(4242, 7, Some((1_795_908_856_793, 119)));
        let observed = components(4242, 7, Some((1_795_908_856_793, 119)));
        let mut f = facts(&observed);
        f.access = AccessVerdict::Unknown("本轮未做跨用户 attach 实测".to_string());
        let confirmation = confirm_target(&expected, &f);
        assert!(matches!(
            confirmation.outcome(TargetCheck::AccessPermitted),
            Some(CheckOutcome::Unknown(_))
        ));
        assert!(matches!(
            confirmation.verdict,
            ConfirmationVerdict::NeedsUserReselect(_)
        ));
    }

    #[test]
    fn a_real_eacces_is_a_rejection_with_the_actual_error() {
        let expected = components(4242, 7, Some((1_795_908_856_793, 119)));
        let observed = components(4242, 7, Some((1_795_908_856_793, 119)));
        let mut f = facts(&observed);
        f.access = AccessVerdict::Denied("EACCES: /var/root 不可读".to_string());
        let confirmation = confirm_target(&expected, &f);
        assert!(matches!(
            confirmation.verdict,
            ConfirmationVerdict::Rejected(ref detail) if detail.contains("EACCES")
        ));
    }

    #[test]
    fn a_process_name_containing_java_is_not_a_jvm_characteristic() {
        let expected = components(4242, 7, Some((1_795_908_856_793, 119)));
        let observed = components(4242, 7, Some((1_795_908_856_793, 119)));
        let mut f = facts(&observed);
        f.jvm_candidate = false;
        f.jvm_candidate_evidence = "仅进程名含 java，无 JVM 特征".to_string();
        let confirmation = confirm_target(&expected, &f);
        assert!(matches!(
            confirmation.outcome(TargetCheck::JvmCharacteristic),
            Some(CheckOutcome::Fail(_))
        ));
        assert!(matches!(
            confirmation.verdict,
            ConfirmationVerdict::Rejected(_)
        ));
    }

    #[test]
    fn a_dead_process_fails_the_first_check() {
        let expected = components(4242, 7, Some((1_795_908_856_793, 119)));
        let observed = components(4242, 7, Some((1_795_908_856_793, 119)));
        let mut f = facts(&observed);
        f.process_alive = false;
        let confirmation = confirm_target(&expected, &f);
        assert!(matches!(
            confirmation.outcome(TargetCheck::ProcessAlive),
            Some(CheckOutcome::Fail(_))
        ));
    }

    #[test]
    fn the_six_checks_keep_the_spec_order() {
        let expected = components(4242, 7, Some((1_795_908_856_793, 119)));
        let observed = components(4242, 7, Some((1_795_908_856_793, 119)));
        let confirmation = confirm_target(&expected, &facts(&observed));
        let order: Vec<TargetCheck> = confirmation.checks.iter().map(|(k, _)| *k).collect();
        assert_eq!(order, TargetCheck::ALL.to_vec());
    }
}
