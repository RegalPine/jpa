//! `target::identity` —— 目标身份的登记形状，与「**此刻**这个 JVM 还是不是用户点名的那个」
//! 的判据表（`JPA-05-002 §19.1` 的 `target/identity.rs`；`§20.5` 第一条「校验目标身份」
//! 在本 crate 的唯一落点；`JPA-03-004 §3.4/§3.5`、`JPA-02-002 §7.5`、`JPA-ADR-003 D1/D2/D5/D6`）。
//!
//! # 与 `collector-attach::identity` 的分工（为什么这里要再写一张表）
//!
//! 那边做的是「从多个发现源把一个 JVM **认出来**」（分量组 + 四步归并 + 存活期硬约束），
//! 输入是发现源集合；本模块做的是「**执行探针前的那次确认还算不算数**」，输入是
//! 「请求时登记的身份」与「此刻采到的证据」两个快照。两者产出不同的事实，且本 crate
//! 依架构守护**不得**依赖 `jpa-collector-attach`（`crates/diagnostics/Cargo.toml` 的禁边），
//! 所以这里只能是一张**纯判据表**——证据由调用方注入，本模块不 fork 进程、不读 `/proc`、
//! 不碰 attach 管道。把 attach 的实现搬过来既违反禁边，也会让「发现」与「确认」
//! 在两个 crate 里各有一份真相。
//!
//! # 三条绕不过去的判据纪律
//!
//! 1. **实例身份是唯一能证实同一性的分量**。PID、启动时刻、属主 uid 一律只允许
//!    **证伪**：`JPA-02-002 §7.5` 明禁以 PID 作身份（可复用、跨 namespace 不唯一），
//!    ADR-003 D2 的四步归并里**没有**「毫秒相等 ⇒ 同一实例」这一支。用例
//!    [`a_pid_change_with_the_same_instance_is_still_the_same_jvm`] 与
//!    [`an_unavailable_instance_id_never_falls_back_to_pid`] 分别钉住这条的两面。
//! 2. **「不可得」与「未探测」是两件事，且都不等于「否」**（ADR-003 D3/D6）。存活状态
//!    采不到时**不得**按「还活着」走宽松分支，只能落 [`TargetMatch::Indeterminate`]；
//!    反过来，进程已退出则是**实证**，直接落 [`TargetMatch::Different`]——PID 若还在，
//!    那已经是别人的 PID。
//! 3. **只有能与目标对话的通道才能证实同一性**。发现层快照、`ps` 旁证、用户命令行给的
//!    PID 都可以否证一个目标，但都不能证实——`JPA-03-004 §5.5` 末句「PID 必须经过二次
//!    身份验证，不能直接信任请求中的 PID」判的就是这一类通道冒充权威。
//!
//! # 四态之后必须发生什么
//!
//! §3.5 末句：「如果身份无法可靠确认，应要求用户**重新选择目标**，而不是自动执行。」
//! 因此 [`TargetMatch::requires_user_reselection`] 对后三态恒为 `true`，而
//! [`super::resolver::resolve_verified`] 只放行 [`TargetMatch::Same`]——「判据表」与
//! 「闸门」之间不存在第二条通路，也不允许调用方拿一个 `Indeterminate` 去继续执行。

use jpa_domain::capability::{CapabilityState, ProbeValue, UnavailableReason};
use jpa_kernel::{JvmInstanceId, Timestamp};
use jpa_security::EnvironmentLevel;
use serde::{Deserialize, Serialize};

/// 用户在某次操作里点名要追的那个 JVM。
///
/// # 为什么 `instance_id` 是 `Option`
///
/// 目标可以「只有 PID」——CLI 允许 `--pid 4321`，此时发现/attach 侧还没认出实例身份。
/// 把这个事实编码成类型而不是错误码，是为了让「身份未认出」在**每个**需要它的地方都能
/// 被判到：`jpa-instance-identity` 缺失时 `[`crate::planning::planner`]` 拒、
/// [`crate::api::task_api::target_is_bindable`] 拒、本模块的确认直接落
/// [`TargetMatch::Unverifiable`]。若把它压成零值 UUID，三处判据就全被绕过了。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JvmTarget {
    /// 观测 PID（**定位句柄**，不是身份；`JPA-02-002 §7.5`）
    pub pid: u32,
    /// JVM 实例身份（ADR-003 D1）。`None` = 尚未认出，不得当成「就是这一个」
    pub instance_id: Option<JvmInstanceId>,
    /// 进程启动时刻（Unix 毫秒，ADR-003 D2 的毫秒口径）。`None` = 未采集
    pub process_start_time: Option<i64>,
    /// 目标进程属主 uid。`None` = 该平台或本轮未取到（Windows 结构性不可得，
    /// 不得填 0 冒充「root 之外的普通用户」）
    pub uid: Option<u32>,
    /// 人读名称（主类 / 应用名）。**只用于展示与检索**，不参与身份判定
    pub display_name: String,
    /// 环境等级（安全要素的输入，同样不参与身份判定）
    pub environment: EnvironmentLevel,
}

impl JvmTarget {
    /// 由已认出的实例身份构造（发现层 / attach 侧完成归并后的登记形状）。
    #[must_use]
    pub fn identified(
        pid: u32,
        instance_id: JvmInstanceId,
        process_start_time: i64,
        uid: u32,
        display_name: impl Into<String>,
        environment: EnvironmentLevel,
    ) -> Self {
        Self {
            pid,
            instance_id: Some(instance_id),
            process_start_time: Some(process_start_time),
            uid: Some(uid),
            display_name: display_name.into(),
            environment,
        }
    }

    /// 由 PID 构造一个**身份未认出**的目标（`--pid` 直达路径）。
    ///
    /// 三条旁证全留 `None` 而不是零值：零值会被读成「启动时刻已确认为 epoch」「属主
    /// 已确认为 root」，那等于伪造证据。这样的目标过不了 [`confirm_identity`]。
    #[must_use]
    pub fn by_pid(
        pid: u32,
        display_name: impl Into<String>,
        environment: EnvironmentLevel,
    ) -> Self {
        Self {
            pid,
            instance_id: None,
            process_start_time: None,
            uid: None,
            display_name: display_name.into(),
            environment,
        }
    }

    /// 是否已认出实例身份（等价于 [`crate::api::task_api::target_is_bindable`]，
    /// 保留两份是因为调用方分别处在编排层与 API 层，而判据只有一句话）。
    #[must_use]
    pub const fn has_instance_identity(&self) -> bool {
        self.instance_id.is_some()
    }

    /// 是否按生产环境对待（含核心生产，复用 `security` 的等级序，不自立一套）。
    #[must_use]
    pub const fn is_production(&self) -> bool {
        self.environment.is_production()
    }

    /// 审计与授权用的目标标识串：`pid=..;start=..;instance=..`。
    ///
    /// # 三段都在，一个都不能少
    ///
    /// 只写 PID 会让授权记录跨实例泄漏（JVM 重启后 PID 复用，上一张审批直接命中新进程）；
    /// 只写实例身份则审计面看不出当时观测到的是哪个进程。缺位一律落显式占位串而不是
    /// 省略该段——省略会让「没采到」与「采到但为空」在台账里长成同一个字符串。
    #[must_use]
    pub fn audit_key(&self) -> String {
        let start = self
            .process_start_time
            .map_or_else(|| "<unknown>".to_string(), |millis| millis.to_string());
        let instance = self
            .instance_id
            .map_or_else(|| "<unresolved>".to_string(), |id| id.to_string());
        format!("pid={};start={start};instance={instance}", self.pid)
    }
}

/// 证据采集通道。
///
/// 通道之所以要进类型系统：同一条 `instance_id` 值，从 attach 回执里拿到的与从命令行
/// 参数里拿到的，**证据强度完全不同**（§5.5 末句）。没有这个字段，判据表就只能假设
/// 调用方永远诚实。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EvidenceSource {
    /// Attach 握手回执（与目标同机同 attach 命名空间的往返，可证实）
    AttachHandshake,
    /// `getAgentProperties` 回读的 JVM 自报身份（进程内取值，可证实）
    AgentProperty,
    /// 发现层多路枚举的快照（只能证伪：可能陈旧，见 ADR-003 D5）
    DiscoverySnapshot,
    /// 进程表旁证（`ps` 一类，秒级；只能证伪）
    ProcessTable,
    /// 用户在命令行/配置里给出的值（未经验证，只能证伪）
    UserSupplied,
    /// 兜底：通道不明 ⇒ 一律不得证实
    #[default]
    #[serde(other)]
    Unknown,
}

impl EvidenceSource {
    /// 全部通道（含兜底），顺序即证据强度由强到弱。
    pub const ALL: [EvidenceSource; 6] = [
        EvidenceSource::AttachHandshake,
        EvidenceSource::AgentProperty,
        EvidenceSource::DiscoverySnapshot,
        EvidenceSource::ProcessTable,
        EvidenceSource::UserSupplied,
        EvidenceSource::Unknown,
    ];

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            EvidenceSource::AttachHandshake => "ATTACH_HANDSHAKE",
            EvidenceSource::AgentProperty => "AGENT_PROPERTY",
            EvidenceSource::DiscoverySnapshot => "DISCOVERY_SNAPSHOT",
            EvidenceSource::ProcessTable => "PROCESS_TABLE",
            EvidenceSource::UserSupplied => "USER_SUPPLIED",
            EvidenceSource::Unknown => "UNKNOWN",
        }
    }

    /// 反查标签；读不回落 [`EvidenceSource::Unknown`]，不猜一个「看起来像」的通道。
    pub fn parse(text: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|source| source.label() == text)
            .unwrap_or(EvidenceSource::Unknown)
    }

    /// 该通道能否**证实**同一性（§5.5 末句的落点：只有与目标直接对话的两条能）。
    #[must_use]
    pub const fn confirms_identity(self) -> bool {
        matches!(
            self,
            EvidenceSource::AttachHandshake | EvidenceSource::AgentProperty
        )
    }
}

/// 「此刻」关于目标的一条证据快照。
///
/// 每个分量都是 [`ProbeValue`]，为的是把「采到了」与「没采 / 采到但不可信」分开——
/// ADR-003 D3 最后一条：未探测与不可得是两件事，两者都不是「否」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetIdentityEvidence {
    /// 采集通道
    pub source: EvidenceSource,
    /// 采集时刻（用于与登记时刻做先后核对）
    pub observed_at: Timestamp,
    /// 此刻观测到的 PID（可能已被内核复用而不同于登记值）
    pub observed_pid: Option<u32>,
    /// 此刻观测到的实例身份
    pub instance_id: ProbeValue<JvmInstanceId>,
    /// 此刻观测到的进程启动时刻（Unix 毫秒）
    pub process_start_time: ProbeValue<i64>,
    /// 此刻观测到的属主 uid
    pub uid: ProbeValue<u32>,
    /// 此刻进程是否仍存活（ADR-003 D5：只有存活期的观测可用）
    pub process_alive: ProbeValue<bool>,
}

impl TargetIdentityEvidence {
    /// 空证据（只有通道与时刻，四条分量全记为「未探测」）。
    ///
    /// 存在意义是让调用方**必须**逐条填而不是漏填：漏填的默认值是 `unprobed`，
    /// 判据表会因此落 `Indeterminate`，而不是拿着 `None` 当 `false` 蒙混过关。
    #[must_use]
    pub fn new(source: EvidenceSource, observed_at: Timestamp) -> Self {
        Self {
            source,
            observed_at,
            observed_pid: None,
            instance_id: ProbeValue::unprobed(source.label()),
            process_start_time: ProbeValue::unprobed(source.label()),
            uid: ProbeValue::unprobed(source.label()),
            process_alive: ProbeValue::unprobed(source.label()),
        }
    }

    /// 记一条实例身份观测（`state` 由通道诚实给出：用户提供的值就是 `USER_PROVIDED`）。
    #[must_use]
    pub fn with_instance(
        mut self,
        value: Option<JvmInstanceId>,
        state: CapabilityState,
        method: impl Into<String>,
        evidence: impl Into<String>,
    ) -> Self {
        self.instance_id = build_probe(value, state, method, evidence);
        self
    }

    /// 记一条启动时刻观测。
    #[must_use]
    pub fn with_start_time(
        mut self,
        value: Option<i64>,
        state: CapabilityState,
        method: impl Into<String>,
        evidence: impl Into<String>,
    ) -> Self {
        self.process_start_time = build_probe(value, state, method, evidence);
        self
    }

    /// 记一条属主观测。
    #[must_use]
    pub fn with_uid(
        mut self,
        value: Option<u32>,
        state: CapabilityState,
        method: impl Into<String>,
        evidence: impl Into<String>,
    ) -> Self {
        self.uid = build_probe(value, state, method, evidence);
        self
    }

    /// 记一条存活观测（`None` = 探了但得不出结论 / 未探）。
    #[must_use]
    pub fn with_alive(
        mut self,
        value: Option<bool>,
        state: CapabilityState,
        method: impl Into<String>,
        evidence: impl Into<String>,
    ) -> Self {
        self.process_alive = build_probe(value, state, method, evidence);
        self
    }

    /// 记下此刻观测到的 PID（同时保留它，供「PID 漂移但实例相同」这类判定复算）。
    #[must_use]
    pub fn with_observed_pid(mut self, pid: u32) -> Self {
        self.observed_pid = Some(pid);
        self
    }

    /// 缺失分量清单（进拒绝文案，让「为什么不算数」逐条可查）。
    #[must_use]
    pub fn missing(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        for (label, available) in [
            ("instance_id", self.instance_id.is_available()),
            ("process_start_time", self.process_start_time.is_available()),
            ("uid", self.uid.is_available()),
            ("process_alive", self.process_alive.is_available()),
        ] {
            if !available {
                missing.push(label);
            }
        }
        missing
    }

    /// 采集时刻的毫秒值；不可归一化时返回 `None`（不得当成 0 参与先后比较）。
    #[must_use]
    pub fn observed_millis(&self) -> Option<i64> {
        self.observed_at.unix_millis()
    }
}

/// 由值与状态构造 [`ProbeValue`]，把「无值必须带原因」这条不变量收在一处。
fn build_probe<T>(
    value: Option<T>,
    state: CapabilityState,
    method: impl Into<String>,
    evidence: impl Into<String>,
) -> ProbeValue<T> {
    match value {
        Some(value) => ProbeValue::new(value, state, method, evidence),
        None => ProbeValue::absent(state, UnavailableReason::ProbeFailed, method, evidence),
    }
}

/// 目标同一性的四种结论（`§20.5` 第一条 + `§3.5` 末句）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TargetMatch {
    /// 同一实例，可以进入执行
    Same,
    /// 实证不是同一个 JVM（附两侧身份摘要，供「目标已退出 / PID 已复用」的披露）
    Different(String),
    /// 证据不足以区分（附缺哪条，或冲突的两条）
    Indeterminate(String),
    /// 请求侧从未有实例身份，校验无从执行（附该走的补救动作）
    Unverifiable(String),
}

impl TargetMatch {
    /// 落盘标签（进审计 detail 与报告）。
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            TargetMatch::Same => "SAME",
            TargetMatch::Different(_) => "DIFFERENT",
            TargetMatch::Indeterminate(_) => "INDETERMINATE",
            TargetMatch::Unverifiable(_) => "UNVERIFIABLE",
        }
    }

    /// 只有这一态放行执行。
    #[must_use]
    pub const fn is_confirmed(&self) -> bool {
        matches!(self, TargetMatch::Same)
    }

    /// 后三态一律要求用户重新选择目标，**不得自动继续**（§3.5 末句）。
    #[must_use]
    pub const fn requires_user_reselection(&self) -> bool {
        !matches!(self, TargetMatch::Same)
    }

    /// 判定理由（`Same` 没有理由可说，返回 `None` 而不是空串）。
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            TargetMatch::Same => None,
            TargetMatch::Different(text)
            | TargetMatch::Indeterminate(text)
            | TargetMatch::Unverifiable(text) => Some(text),
        }
    }
}

/// 执行一次目标身份确认：把「登记时的身份」与「此刻的证据」摆在同一张判据表上。
///
/// 纯函数——同样的两个入参永远得到同样的结论，因此用例可以逐条复算，也允许在
/// 无 JVM 的环境里跑完全部四态。
#[must_use]
pub fn confirm_identity(expected: &JvmTarget, evidence: &TargetIdentityEvidence) -> TargetMatch {
    // 1. 请求侧连身份都没有：校验这件事本身无从执行。
    let Some(expected_instance) = expected.instance_id else {
        return TargetMatch::Unverifiable(format!(
            "目标 {} 从未认出 JVM 实例身份（PID-only），§20.5 第一条的比对无左侧操作数：须先由发现或 attach 侧归并出实例身份再执行",
            expected.audit_key()
        ));
    };

    // 2. 通道不具备证实能力：即便值对得上也不算数（§5.5 末句）。
    if !evidence.source.confirms_identity() {
        return TargetMatch::Indeterminate(format!(
            "证据通道 {} 只能证伪不能证实同一性（JPA-03-004 §5.5 末句：不得直接信任请求中的 PID）：换用 attach 回执或 agent 属性回读后重试",
            evidence.source.label()
        ));
    }

    // 3. 采集时刻读不出毫秒，或与登记启动时刻自相矛盾：证据本身不可信。
    let Some(observed_millis) = evidence.observed_millis() else {
        return TargetMatch::Indeterminate(
            "证据的采集时刻无法归一化到 Unix 毫秒，新旧无从判定（JPA-02-011 §3.5：时间语义必须显式）"
                .to_string(),
        );
    };
    if let Some(started_at) = expected.process_start_time {
        if observed_millis < started_at {
            return TargetMatch::Indeterminate(format!(
                "证据采集时刻 {observed_millis} 早于目标登记启动时刻 {started_at}，物理上不可能：判据不可信，按不确定处理而不是选边"
            ));
        }
    }

    // 4. 进程已退出是**实证**：此刻那个 PID 若还在，已是别家的 PID。
    if evidence.process_alive.is_available() && evidence.process_alive.value == Some(false) {
        return TargetMatch::Different(format!(
            "目标进程已退出（探针 {}），登记身份 {expected_instance} 不再存在；即使 PID {} 仍被命中也是复用",
            evidence.process_alive.method, expected.pid
        ));
    }

    // 5. 存活未探测/不可得 ⇒ ADR-003 D5 的存活期约束不成立，不得走宽松分支。
    if !evidence.process_alive.is_available() {
        return TargetMatch::Indeterminate(format!(
            "存活状态未取到直接证据（{}），身份只能在进程存活期间确认（ADR-003 D5）：缺失分量 {:?}",
            evidence.process_alive.state.label(),
            evidence.missing()
        ));
    }

    // 6. 实例身份是唯一的证实手段：没采到就退回 PID，等于把 §7.5 的禁令写回实现里。
    if !evidence.instance_id.is_available() {
        return TargetMatch::Indeterminate(format!(
            "通道 {} 未回读到实例身份（状态 {:?}），不得降级为「PID {} 相同即同一实例」（JPA-02-002 §7.5）：缺失分量 {:?}",
            evidence.source.label(),
            evidence.instance_id.state.label(),
            expected.pid,
            evidence.missing()
        ));
    }
    let observed_instance = evidence
        .instance_id
        .value
        .expect("上面的 is_available() 已保证有值");
    if observed_instance != expected_instance {
        return TargetMatch::Different(format!(
            "此刻的实例身份 {observed_instance} 与用户点名的 {expected_instance} 不是同一个 JVM：拒绝执行，不得改绑"
        ));
    }

    // 7. 同一身份下旁证互相矛盾 ⇒ 保留双方证据判不确定，不选边（ADR-003 D3 的 CONFLICTED）。
    if let Some(expected_start) = expected.process_start_time {
        if evidence.process_start_time.is_available()
            && evidence.process_start_time.value != Some(expected_start)
        {
            return TargetMatch::Indeterminate(format!(
                "实例身份一致但启动时刻冲突：登记 {expected_start} vs 观测 {:?}（探针 {}）：两侧证据都保留，按不确定处理",
                evidence.process_start_time.value, evidence.process_start_time.method
            ));
        }
    }
    if let Some(expected_uid) = expected.uid {
        if evidence.uid.is_available() && evidence.uid.value != Some(expected_uid) {
            return TargetMatch::Indeterminate(format!(
                "实例身份一致但属主冲突：登记 uid {expected_uid} vs 观测 {:?}（探针 {}）：两侧证据都保留，按不确定处理",
                evidence.uid.value, evidence.uid.method
            ));
        }
    }

    // 8. 观测 PID 漂移**不改变**结论：PID 是句柄不是身份（§7.5）。
    TargetMatch::Same
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: i64 = 1_700_000_000_000;
    const UID: u32 = 501;

    fn instance() -> JvmInstanceId {
        JvmInstanceId::parse("01a241da-44cf-71d8-a355-1ee70e81f7db").expect("固定的合法 UUID")
    }

    fn other_instance() -> JvmInstanceId {
        JvmInstanceId::parse("0fcd4e3a-2f6b-7c11-9a44-6b1d2c3e4f50").expect("固定的合法 UUID")
    }

    fn target() -> JvmTarget {
        JvmTarget::identified(
            1234,
            instance(),
            AT,
            UID,
            "com.example.OrderService",
            EnvironmentLevel::Production,
        )
    }

    fn now() -> Timestamp {
        Timestamp::from_unix_millis(AT + 60_000)
    }

    /// 一份「全绿」证据：通道可证实 + 四条分量都是直接证据。
    fn sound() -> TargetIdentityEvidence {
        TargetIdentityEvidence::new(EvidenceSource::AttachHandshake, now())
            .with_observed_pid(1234)
            .with_instance(
                Some(instance()),
                CapabilityState::Verified,
                "attach.getVmIdentity",
                "回执字段 jvmInstanceId",
            )
            .with_start_time(
                Some(AT),
                CapabilityState::Verified,
                "attach.VM.uptime",
                "反推 1700000000000",
            )
            .with_uid(Some(UID), CapabilityState::Observed, "ps -o uid", "uid=501")
            .with_alive(Some(true), CapabilityState::Observed, "kill -0", "进程表内")
    }

    #[test]
    fn four_states_are_named_and_only_same_passes() {
        let same = TargetMatch::Same;
        let different = TargetMatch::Different("x".into());
        let indeterminate = TargetMatch::Indeterminate("y".into());
        let unverifiable = TargetMatch::Unverifiable("z".into());
        assert_eq!(same.label(), "SAME");
        assert_eq!(different.label(), "DIFFERENT");
        assert_eq!(indeterminate.label(), "INDETERMINATE");
        assert_eq!(unverifiable.label(), "UNVERIFIABLE");
        assert!(same.is_confirmed());
        for verdict in [&different, &indeterminate, &unverifiable] {
            assert!(
                verdict.requires_user_reselection(),
                "{} 都必须要求重新选择目标（§3.5 末句）",
                verdict.label()
            );
        }
        assert!(!same.requires_user_reselection());
        assert_eq!(same.reason(), None, "放行不编理由");
        assert_eq!(different.reason(), Some("x"));
    }

    #[test]
    fn verdicts_and_evidence_survive_serde() {
        for verdict in [
            TargetMatch::Same,
            TargetMatch::Different("不是同一个".into()),
            TargetMatch::Indeterminate("缺存活证据".into()),
            TargetMatch::Unverifiable("PID-only".into()),
        ] {
            let text = serde_json::to_string(&verdict).expect("序列化");
            assert_eq!(
                serde_json::from_str::<TargetMatch>(&text).expect("反"),
                verdict,
                "{text}"
            );
        }
        let evidence = sound();
        let text = serde_json::to_string(&evidence).expect("序列化");
        assert_eq!(
            serde_json::from_str::<TargetIdentityEvidence>(&text).expect("反"),
            evidence
        );
    }

    #[test]
    fn a_directly_observed_target_is_confirmed() {
        assert_eq!(confirm_identity(&target(), &sound()), TargetMatch::Same);
    }

    #[test]
    fn a_pid_only_target_is_unverifiable_not_denied() {
        // PID-only 既不能算通过也不能算「不是同一个」——它缺的是左侧操作数。
        let by_pid = JvmTarget::by_pid(4321, "App", EnvironmentLevel::Development);
        let verdict = confirm_identity(&by_pid, &sound());
        let TargetMatch::Unverifiable(reason) = verdict else {
            panic!("PID-only 必须落 Unverifiable，实得 {verdict:?}");
        };
        assert!(reason.contains("pid=4321"), "{reason}");
        assert!(reason.contains("§20.5"), "理由必须指回规范条款：{reason}");
    }

    #[test]
    fn a_foreign_channel_can_never_confirm_identity() {
        // 反证：用户在命令行给了同一个 instance id，值完全对得上，仍不算数。
        for source in [
            EvidenceSource::UserSupplied,
            EvidenceSource::DiscoverySnapshot,
            EvidenceSource::ProcessTable,
            EvidenceSource::Unknown,
        ] {
            let evidence = sound();
            let evidence = TargetIdentityEvidence { source, ..evidence };
            let verdict = confirm_identity(&target(), &evidence);
            assert_eq!(
                verdict.label(),
                "INDETERMINATE",
                "通道 {} 不得证实同一性（§5.5 末句）",
                source.label()
            );
        }
    }

    #[test]
    fn an_exited_process_is_a_falsification_not_a_missing_fact() {
        let evidence =
            sound().with_alive(Some(false), CapabilityState::Observed, "kill -0", "ESRCH");
        let verdict = confirm_identity(&target(), &evidence);
        let TargetMatch::Different(reason) = verdict else {
            panic!("已退出的目标必须实证为不同，实得 {verdict:?}");
        };
        assert!(
            reason.contains("复用"),
            "要给出「PID 可能是别人的」这一后果：{reason}"
        );
    }

    #[test]
    fn an_unprobed_liveness_does_not_read_as_alive() {
        // ADR-003 D5：存活期是硬约束，「没探」不得被读成「还活着」。
        let evidence = sound().with_alive(None, CapabilityState::Unknown, "kill -0", "未执行");
        assert_eq!(
            confirm_identity(&target(), &evidence).label(),
            "INDETERMINATE"
        );
    }

    #[test]
    fn an_unavailable_instance_id_never_falls_back_to_pid() {
        let evidence =
            sound().with_instance(None, CapabilityState::Unavailable, "attach", "属性表无该键");
        let verdict = confirm_identity(&target(), &evidence);
        let TargetMatch::Indeterminate(reason) = verdict else {
            panic!("实例身份缺失只能不确定，实得 {verdict:?}");
        };
        assert!(
            reason.contains("JPA-02-002 §7.5"),
            "理由必须点名被禁的那条退路：{reason}"
        );
    }

    #[test]
    fn a_different_instance_identity_is_a_hard_refusal() {
        let evidence = sound().with_instance(
            Some(other_instance()),
            CapabilityState::Verified,
            "attach",
            "另一实例",
        );
        let verdict = confirm_identity(&target(), &evidence);
        let TargetMatch::Different(reason) = verdict else {
            panic!("身份不符必须实证为不同，实得 {verdict:?}");
        };
        assert!(reason.contains("不得改绑"), "{reason}");
    }

    #[test]
    fn conflicting_side_evidence_against_a_matching_instance_stays_indeterminate() {
        // 同一身份 + 不同启动时刻：两份证据都在，判据表不许选边。
        let evidence = sound().with_start_time(
            Some(AT + 1_000),
            CapabilityState::Verified,
            "attach",
            "反推不同",
        );
        assert_eq!(
            confirm_identity(&target(), &evidence).label(),
            "INDETERMINATE"
        );
        let uid_evidence =
            sound().with_uid(Some(0), CapabilityState::Observed, "ps -o uid", "属主不同");
        assert_eq!(
            confirm_identity(&target(), &uid_evidence).label(),
            "INDETERMINATE"
        );
    }

    #[test]
    fn a_pid_change_with_the_same_instance_is_still_the_same_jvm() {
        // PID 是句柄不是身份：容器内外、namespace 变化都会让 PID 漂移而实例不变。
        let evidence = sound().with_observed_pid(9999);
        assert_eq!(confirm_identity(&target(), &evidence), TargetMatch::Same);
    }

    #[test]
    fn evidence_older_than_the_process_start_is_not_believable() {
        let evidence = TargetIdentityEvidence::new(
            EvidenceSource::AttachHandshake,
            Timestamp::from_unix_millis(AT - 10_000),
        )
        .with_instance(
            Some(instance()),
            CapabilityState::Verified,
            "attach",
            "回执",
        )
        .with_alive(Some(true), CapabilityState::Observed, "kill -0", "进程表内");
        assert_eq!(
            confirm_identity(&target(), &evidence).label(),
            "INDETERMINATE",
            "采集时刻早于进程启动的证据是自相矛盾的，不能拿来判 Same"
        );
    }

    #[test]
    fn an_unnormalizable_observed_time_is_not_read_as_zero() {
        let mut evidence = sound();
        evidence.observed_at = Timestamp::from_unix_millis(AT);
        evidence.observed_at.normalized_value = None;
        assert_eq!(
            confirm_identity(&target(), &evidence).label(),
            "INDETERMINATE"
        );
    }

    #[test]
    fn audit_key_carries_all_three_segments_and_placeholders_for_gaps() {
        let key = target().audit_key();
        assert!(key.contains("pid=1234"), "{key}");
        assert!(key.contains(&instance().to_string()), "{key}");
        assert!(
            key.contains(&AT.to_string()),
            "重启后 PID 相同但启动时刻不同 ⇒ 授权键必须变：{key}"
        );
        let loose = JvmTarget::by_pid(1234, "App", EnvironmentLevel::Development).audit_key();
        assert!(loose.contains("<unresolved>"), "{loose}");
        assert!(loose.contains("<unknown>"), "{loose}");
        assert_ne!(key, loose, "同一 PID 的两种登记形状不得读成同一个目标");
    }

    #[test]
    fn by_pid_leaves_every_side_evidence_unset_instead_of_zero() {
        let target = JvmTarget::by_pid(4321, "App", EnvironmentLevel::Development);
        assert_eq!(target.instance_id, None);
        assert_eq!(
            target.process_start_time, None,
            "零值会被读成「已确认为 epoch」"
        );
        assert_eq!(target.uid, None, "零值会被读成「已确认为 root」");
        assert!(!target.has_instance_identity());
        assert!(!target.is_production());
    }

    #[test]
    fn evidence_channels_round_trip_and_unknown_tags_degrade() {
        for source in EvidenceSource::ALL {
            assert_eq!(EvidenceSource::parse(source.label()), source);
            let json = serde_json::to_string(&source).expect("序列化");
            assert_eq!(
                serde_json::from_str::<EvidenceSource>(&json).expect("反"),
                source,
                "{json}"
            );
        }
        let forward: EvidenceSource =
            serde_json::from_str("\"A_CHANNEL_ADDED_LATER\"").expect("向前兼容");
        assert_eq!(forward, EvidenceSource::Unknown);
        assert!(!EvidenceSource::Unknown.confirms_identity());
        assert_eq!(
            EvidenceSource::ALL
                .iter()
                .filter(|source| source.confirms_identity())
                .count(),
            2,
            "只有 attach 回执与 agent 属性两条通道可证实"
        );
    }

    #[test]
    fn empty_evidence_lists_every_missing_component_instead_of_blaming_the_target() {
        let evidence = TargetIdentityEvidence::new(EvidenceSource::AgentProperty, now());
        assert_eq!(
            evidence.missing(),
            vec!["instance_id", "process_start_time", "uid", "process_alive"]
        );
        assert!(evidence.observed_millis().is_some());
    }
}
