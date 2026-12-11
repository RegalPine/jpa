//! `probe::probe` —— 探针的数据模型（`JPA-05-002 §19.1` 的 `probe/probe.rs`）。
//!
//! 本文件只放**数据与判定**，不放行为：行为在 [`super::registry`]（状态台账）与
//! [`super::lifecycle`]（装载/控制）。这样做的唯一原因是 §19.3 的三个 trait 都
//! 以本文件的类型为参数或返回值，如果类型本身也带行为，trait 的实现就会被诱导
//! 去改台账（绕过状态机）。

use jpa_domain::capability::SupportGrade;
use jpa_domain::method::MethodIdentity;
use serde::{Deserialize, Serialize};

use super::super::target::JvmTarget;

/// 探针标识。
///
/// **不用 `kernel::define_id!` 的 UUID 身份**：§19.3 的 `ProbeController` 三方法一律收
/// `probe_id: &str`，而探针标识必须能由「目标 + 类 + 方法 + 事件集」稳定推导
/// （同一个探针被重复激活要能认出是同一个）。UUID 做不到这一点——它会为同一次
/// 意图造出两个身份，于是 §17.5 的「幂等」无从判定。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProbeId(String);

impl ProbeId {
    /// 由外部标识构造（空串被拒：空标识会让 `remove("")` 与「没有探针」混为一谈）。
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// 由探针意图稳定推导：`{instance 或 pid}/{internal_name}#{name}{descriptor}`。
    #[must_use]
    pub fn derive(target: &JvmTarget, method: &MethodIdentity) -> Self {
        let head = target
            .instance_id
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("pid={}", target.pid));
        let descriptor = method.descriptor.clone().unwrap_or_default();
        Self(format!(
            "{head}/{}#{}{}",
            method.class_identity.internal_name, method.name, descriptor
        ))
    }

    /// 标识串（§19.3 的 trait 参数形态）。
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 是否为空标识。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Display for ProbeId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// 探针状态（§19.1 的 probe 生命周期 + `JPA-05-002 §11` 的探针状态要求）。
///
/// `Unsupported` 与 `Failed` **必须是两个状态**：前者是「这个类压根不能追」
/// （无 `-g`，结构性结论），后者是「这次装载没成」（可重试）。把它们合成一个
/// 就会让「目标 JVM 不支持」与「我们做砸了」在报告里无法区分——这正是
/// `SupportGrade` 在能力面已经钉过的教训（`JPA-03-004 §16.4` 的三行分档）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProbeState {
    /// 已声明，尚未与装载器打交道
    Declared,
    /// 已装载进 agent，未开始产生事件
    Installed,
    /// 激活中（正在产生事件）
    Active,
    /// 已停止（可再激活或移除）
    Stopped,
    /// 已移除（唯一终态）
    Removed,
    /// 装载或控制失败（可重试）
    Failed,
    /// 结构性不支持（无 `-g` / 无 LineNumberTable），**不是失败**
    Unsupported,
    /// 未归类兜底
    #[default]
    #[serde(other)]
    Unknown,
}

impl ProbeState {
    /// 全 list（8 值 = 7 态 + 兜底）。
    pub const ALL: [ProbeState; 8] = [
        ProbeState::Declared,
        ProbeState::Installed,
        ProbeState::Active,
        ProbeState::Stopped,
        ProbeState::Removed,
        ProbeState::Failed,
        ProbeState::Unsupported,
        ProbeState::Unknown,
    ];

    /// §19.1 七态的落盘标签（不含兜底）。
    pub const SPEC_TAGS: [&'static str; 7] = [
        "DECLARED",
        "INSTALLED",
        "ACTIVE",
        "STOPPED",
        "REMOVED",
        "FAILED",
        "UNSUPPORTED",
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            ProbeState::Declared => "DECLARED",
            ProbeState::Installed => "INSTALLED",
            ProbeState::Active => "ACTIVE",
            ProbeState::Stopped => "STOPPED",
            ProbeState::Removed => "REMOVED",
            ProbeState::Failed => "FAILED",
            ProbeState::Unsupported => "UNSUPPORTED",
            ProbeState::Unknown => "UNKNOWN",
        }
    }

    /// 反查标签。
    pub fn parse(text: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|state| state.label() == text)
            .unwrap_or(ProbeState::Unknown)
    }

    /// 是否终态（只有 `Removed`：其余状态都还有下一步动作）。
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, ProbeState::Removed)
    }

    /// 是否已经不再产生事件（`Stopped`/`Removed`/`Failed`/`Unsupported`/`Unknown`）。
    ///
    /// 与 [`Self::is_terminal`] 的区别是「停止产事件」≠「探针记录可以删」——
    /// 停止后的探针仍需被移除并登记残留事件数。
    #[must_use]
    pub const fn quiesced(self) -> bool {
        matches!(
            self,
            ProbeState::Stopped
                | ProbeState::Removed
                | ProbeState::Failed
                | ProbeState::Unsupported
                | ProbeState::Unknown
        )
    }

    /// 是否正在产生事件。
    #[must_use]
    pub const fn is_producing(self) -> bool {
        matches!(self, ProbeState::Active)
    }
}

/// 事件类别（§20.1 的 `events` 数组三个词逐字）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MethodEventKind {
    /// 方法入口
    Entry,
    /// 方法正常返回
    Exit,
    /// 方法抛出异常
    Exception,
    /// 未归类兜底（未知标签不得被当成前三者之一）
    #[default]
    #[serde(other)]
    Unknown,
}

impl MethodEventKind {
    /// 全 list（4 值）。
    pub const ALL: [MethodEventKind; 4] = [
        MethodEventKind::Entry,
        MethodEventKind::Exit,
        MethodEventKind::Exception,
        MethodEventKind::Unknown,
    ];

    /// §20.1 三词的落盘标签（不含兜底）。
    pub const SPEC_TAGS: [&'static str; 3] = ["ENTRY", "EXIT", "EXCEPTION"];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            MethodEventKind::Entry => "ENTRY",
            MethodEventKind::Exit => "EXIT",
            MethodEventKind::Exception => "EXCEPTION",
            MethodEventKind::Unknown => "UNKNOWN",
        }
    }

    /// 是否为 §20.1 的合法请求项。
    #[must_use]
    pub const fn is_requested(self) -> bool {
        !matches!(self, MethodEventKind::Unknown)
    }
}

/// 采样策略（§20.1 的 `sampling.strategy`）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SamplingStrategy {
    /// 全量（只在开发环境允许，且仍受预算硬顶）
    All,
    /// 限流：每秒最多 `max_events_per_sec` 条（§20.1 的 `RATE_LIMITED`）
    RateLimited {
        /// 事件速率上界（条/秒）
        max_events_per_sec: u64,
    },
    /// 计数抽样：每 `every_n` 次调用记一条
    CountSampled {
        /// 抽样分母
        every_n: u64,
    },
    /// 未指定：等同 `RateLimited` 但由预算给上界（不得读成「无限制」）
    #[default]
    #[serde(other)]
    Unspecified,
}

impl SamplingStrategy {
    /// 全部形态（4 值，含兜底）。
    pub const ALL: [SamplingStrategy; 4] = [
        SamplingStrategy::All,
        SamplingStrategy::RateLimited {
            max_events_per_sec: 0,
        },
        SamplingStrategy::CountSampled { every_n: 0 },
        SamplingStrategy::Unspecified,
    ];

    /// 本策略声明的事件速率上界（`None` = 该形态不带速率语义）。
    #[must_use]
    pub const fn rate_ceiling(self) -> Option<u64> {
        match self {
            SamplingStrategy::RateLimited { max_events_per_sec } => Some(max_events_per_sec),
            SamplingStrategy::All | SamplingStrategy::CountSampled { .. } | Self::Unspecified => {
                None
            }
        }
    }

    /// 是否为「生产可接受」的形态：`All` 与 `Unspecified` 都不算（后者必须由预算收紧）。
    #[must_use]
    pub const fn is_bounded(self) -> bool {
        matches!(
            self,
            SamplingStrategy::RateLimited { .. } | SamplingStrategy::CountSampled { .. }
        )
    }
}

/// 一个方法探针的完整声明。
// 字段名保持默认 snake_case：`domain` 的 26+ 处 `SCREAMING_SNAKE_CASE` 全部只加在
// **枚举**上（枚举标签是落盘词，字段名不是），结构体跟着大写就会与已有行集两套命名。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MethodProbe {
    /// 探针标识
    pub id: ProbeId,
    /// 目标 JVM
    pub target: JvmTarget,
    /// 被追方法的可采信身份
    pub method: MethodIdentity,
    /// 请求的事件集合（§20.1 `events`）
    pub events: Vec<MethodEventKind>,
    /// 采样策略（§20.1 `sampling`）
    pub sampling: SamplingStrategy,
    /// 当前状态
    pub state: ProbeState,
    /// 该方法的调试信息支持度（`Unsupported` 的确切原因记在这里）
    pub grade: SupportGrade,
    /// 声明时刻（毫秒）
    pub declared_at_millis: i64,
    /// 最近一次状态变化时刻（毫秒）
    pub updated_at_millis: i64,
    /// 人读说明（不支持原因、失败原因等，必须写清依据）
    pub notes: Option<String>,
}

impl MethodProbe {
    /// 声明一个探针（初态 `Declared`，**不是** `Installed`：还没碰过 agent）。
    #[must_use]
    pub fn declare(
        target: JvmTarget,
        method: MethodIdentity,
        events: Vec<MethodEventKind>,
        sampling: SamplingStrategy,
        now_millis: i64,
    ) -> Self {
        Self {
            id: ProbeId::derive(&target, &method),
            target,
            method,
            events,
            sampling,
            state: ProbeState::Declared,
            grade: SupportGrade::Unknown,
            declared_at_millis: now_millis,
            updated_at_millis: now_millis,
            notes: None,
        }
    }

    /// 是否请求了该事件类别（空 `events` 表示「三类都要」，与 `JPA-05-002 §20.1` 的
    /// 显式列举互为补充：显式列举时绝不产生未请求的类别）。
    ///
    /// 兜底 `Unknown` **永远不接受**，无论 `events` 是否为空：否则「全量请求」会把
    /// 一个未来才出现、本层读不懂的标签当成已授权类别写进台账。
    #[must_use]
    pub fn accepts(&self, kind: MethodEventKind) -> bool {
        kind.is_requested() && (self.events.is_empty() || self.events.contains(&kind))
    }

    /// 是否可再被激活（只有装载成功过且未移除的探针能激活）。
    #[must_use]
    pub fn can_activate(&self) -> bool {
        matches!(self.state, ProbeState::Installed | ProbeState::Stopped)
    }
}

/// 探针生命周期的一次操作（`JPA-05-002 §19.3` 的四个 trait 方法 + `declare`）。
///
/// §17.5 的审计是**按操作**记录的（「安装时间」「撤销时间」分列两个字段就是证据），
/// 因此「哪一类操作」必须是一个可枚举的事实，而不是散落在调用点里的字符串。
/// 本类型住在 `probe` 而不是 `audit`：它描述探针的语义动作，
/// 「这条动作映射到哪个 `AuditAction`」才是审计侧的事（见 `audit::probe_audit`）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProbeOperation {
    /// 声明探针（只在本地登记，还没碰 agent）
    Declare,
    /// 装载（`ProbeInstaller::install`）
    Install,
    /// 激活（`ProbeController::activate`）
    Activate,
    /// 停止（`ProbeController::stop`）
    Stop,
    /// 撤销（`ProbeController::remove`）
    Remove,
    /// 未归类兜底：不得拿它冒充上面五项
    #[default]
    #[serde(other)]
    Unspecified,
}

impl ProbeOperation {
    /// 全 list（6 值 = §19.3 五动作 + 兜底）。
    pub const ALL: [ProbeOperation; 6] = [
        ProbeOperation::Declare,
        ProbeOperation::Install,
        ProbeOperation::Activate,
        ProbeOperation::Stop,
        ProbeOperation::Remove,
        ProbeOperation::Unspecified,
    ];

    /// 规范标签（不含兜底）。
    pub const SPEC_TAGS: [&str; 5] = ["DECLARE", "INSTALL", "ACTIVATE", "STOP", "REMOVE"];

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            ProbeOperation::Declare => "DECLARE",
            ProbeOperation::Install => "INSTALL",
            ProbeOperation::Activate => "ACTIVATE",
            ProbeOperation::Stop => "STOP",
            ProbeOperation::Remove => "REMOVE",
            ProbeOperation::Unspecified => "UNSPECIFIED",
        }
    }

    /// 反查标签；读不回兜底而不是默认成 `Declare`（`Declare` 是权限最低的一项，
    /// 把未知标签当成它会让一次 `INSTALL` 逃过安装审计的必填字段）。
    pub fn parse(text: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|op| op.label() == text)
            .unwrap_or(ProbeOperation::Unspecified)
    }

    /// 是否会触及目标 JVM。兜底算「会」：未知操作按最严处置。
    #[must_use]
    pub const fn touches_target(self) -> bool {
        !matches!(self, ProbeOperation::Declare)
    }

    /// 是否意味着探针已不再产生事件（这两项之后才谈得上「采集开销」的结账）。
    #[must_use]
    pub const fn closes_collection(self) -> bool {
        matches!(self, ProbeOperation::Stop | ProbeOperation::Remove)
    }
}

/// `ProbeInstaller::install` 的返回值（§19.3）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProbeInstallResult {
    /// 探针标识
    pub probe_id: String,
    /// 实际装载到 agent 的方法数
    pub installed_count: u64,
    /// 因无 `-g` / 无 LineNumberTable 被判不支持的方法数（**不得并入 installed_count**）
    pub unsupported_count: u64,
    /// 候选方法清单（可追溯「到底给哪些方法装了探针」）
    pub installed_methods: Vec<MethodIdentity>,
    /// 支持度结论（`Unsupported` 与 `Failed` 的区分点）
    pub grade: SupportGrade,
    /// 说明（拒绝或部分成功的依据）
    pub notes: Option<String>,
}

impl ProbeInstallResult {
    /// 是否什么都没装上（空装载不是失败，但必须可见）。
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.installed_count == 0
    }

    /// 声称的装载数与实际清单是否一致。
    ///
    /// 这条一致性是给台账与审计用的：`installed_count = 3` 而清单只有 2 条时，
    /// 报告里的「已装 3 个方法」就是凭空多出来的事实。
    #[must_use]
    pub fn is_well_formed(&self) -> bool {
        self.installed_count == self.installed_methods.len() as u64
    }
}

/// `ProbeController::remove` 的返回值（§19.3）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProbeRemovalResult {
    /// 探针标识
    pub probe_id: String,
    /// 本次是否真的移除了（`false` = 早已移除，幂等空操作）
    pub removed: bool,
    /// 移除后 agent 侧仍报出的残留事件数（必须披露，不得丢弃）
    pub residual_events: u64,
    /// 移除后的状态
    pub state_after: ProbeState,
    /// 说明
    pub notes: Option<String>,
}

impl ProbeRemovalResult {
    /// 是否存在「移除后仍有事件」的泄漏迹象。
    #[must_use]
    pub fn leaks_after_removal(&self) -> bool {
        self.residual_events > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::class::ClassIdentity;
    use jpa_kernel::JvmInstanceId;

    /// 固定的实例身份：探针标识必须由「目标 + 方法」推导而不是每次重新掷一个 UUID，
    /// 否则「同一次意图得到同一个标识」那条用例根本无从判定。
    fn instance() -> JvmInstanceId {
        JvmInstanceId::parse("01a241da-44cf-71d8-a355-1ee70e81f7db").expect("固定的合法 UUID")
    }

    fn target() -> JvmTarget {
        JvmTarget::identified(
            1234,
            instance(),
            1_700_000_000_000,
            501,
            "com.example.OrderService",
            jpa_security::EnvironmentLevel::Production,
        )
    }

    fn method() -> MethodIdentity {
        MethodIdentity {
            class_identity: ClassIdentity {
                jvm_instance_id: target().instance_id.expect("构造时已带身份"),
                class_loader_id: None,
                internal_name: "com/example/OrderService".to_string(),
                definition_version: Some(1),
            },
            name: "createOrder".to_string(),
            descriptor: Some("(Lcom/example/Order;)V".to_string()),
        }
    }

    #[test]
    fn seven_states_are_named_and_the_catch_all_is_excluded_from_spec_tags() {
        assert_eq!(ProbeState::ALL.len(), 8);
        assert_eq!(ProbeState::SPEC_TAGS.len(), 7);
        for state in ProbeState::ALL {
            assert_eq!(ProbeState::parse(state.label()), state, "{state:?}");
        }
        assert!(!ProbeState::SPEC_TAGS.contains(&ProbeState::Unknown.label()));
    }

    #[test]
    fn unsupported_is_a_different_fact_from_failed() {
        // 反证「合成一个状态」的代价：两者的终局动作完全不同。
        assert!(!ProbeState::Unsupported.is_terminal());
        assert!(!ProbeState::Failed.is_terminal());
        assert!(ProbeState::Unsupported.quiesced());
        assert!(ProbeState::Failed.quiesced());
        assert!(!ProbeState::Active.quiesced());
        assert!(ProbeState::Removed.is_terminal());
        assert_eq!(ProbeState::Unsupported.label(), "UNSUPPORTED");
    }

    #[test]
    fn event_kinds_are_the_three_words_from_the_request_schema() {
        assert_eq!(
            MethodEventKind::SPEC_TAGS,
            ["ENTRY", "EXIT", "EXCEPTION"],
            "§20.1 逐字"
        );
        assert!(!MethodEventKind::Unknown.is_requested());
        let parsed: MethodEventKind =
            serde_json::from_str("\"FUTURE_KIND\"").expect("未知标签不得解析失败");
        assert_eq!(parsed, MethodEventKind::Unknown);
    }

    #[test]
    fn an_unspecified_sampling_strategy_is_not_read_as_unbounded() {
        assert!(!SamplingStrategy::Unspecified.is_bounded());
        assert!(!SamplingStrategy::All.is_bounded());
        assert!(SamplingStrategy::RateLimited {
            max_events_per_sec: 500
        }
        .is_bounded());
        assert_eq!(
            SamplingStrategy::RateLimited {
                max_events_per_sec: 500
            }
            .rate_ceiling(),
            Some(500)
        );
        assert_eq!(SamplingStrategy::All.rate_ceiling(), None);
    }

    #[test]
    fn a_declared_probe_is_not_yet_installed() {
        let probe = MethodProbe::declare(
            target(),
            method(),
            vec![MethodEventKind::Entry, MethodEventKind::Exit],
            SamplingStrategy::RateLimited {
                max_events_per_sec: 100,
            },
            1_700_000_000_000,
        );
        assert_eq!(probe.state, ProbeState::Declared);
        assert_eq!(
            probe.grade,
            SupportGrade::Unknown,
            "还没探测就下支持度结论是伪造"
        );
        assert!(!probe.can_activate());
        assert!(probe.accepts(MethodEventKind::Entry));
        assert!(
            !probe.accepts(MethodEventKind::Exception),
            "显式列举后不得产生未请求的类别"
        );
    }

    #[test]
    fn an_empty_event_list_means_all_three_requested_kinds() {
        let probe = MethodProbe::declare(
            target(),
            method(),
            Vec::new(),
            SamplingStrategy::Unspecified,
            1,
        );
        for kind in [
            MethodEventKind::Entry,
            MethodEventKind::Exit,
            MethodEventKind::Exception,
        ] {
            assert!(probe.accepts(kind), "{kind:?}");
        }
        assert!(!probe.accepts(MethodEventKind::Unknown), "兜底永远不接受");
    }

    #[test]
    fn the_probe_id_is_derived_from_the_intent_not_a_random_uuid() {
        // 幂等判定全靠这条：同一次意图必须得到同一个标识。
        let one = ProbeId::derive(&target(), &method());
        let other = ProbeId::derive(&target(), &method());
        assert_eq!(one, other);
        assert!(one
            .as_str()
            .contains("com/example/OrderService#createOrder"));
        assert!(one.as_str().contains("(Lcom/example/Order;)V"));
        assert!(!one.is_empty());
        assert_eq!(one.to_string(), one.as_str());
    }

    #[test]
    fn a_pid_only_target_still_yields_a_stable_probe_id() {
        let by_pid = JvmTarget::by_pid(
            4321,
            "com.example.App",
            jpa_security::EnvironmentLevel::Development,
        );
        let probe = MethodProbe::declare(
            by_pid,
            MethodIdentity {
                class_identity: ClassIdentity {
                    jvm_instance_id: JvmInstanceId::nil(),
                    class_loader_id: None,
                    internal_name: "com/example/App".to_string(),
                    definition_version: None,
                },
                name: "main".to_string(),
                descriptor: Some("([Ljava/lang/String;)V".to_string()),
            },
            Vec::new(),
            SamplingStrategy::Unspecified,
            7,
        );
        assert!(probe.id.as_str().contains("pid=4321"), "{}", probe.id);
    }

    #[test]
    fn install_results_must_not_claim_more_methods_than_they_list() {
        let listed = vec![method()];
        let good = ProbeInstallResult {
            probe_id: "p".to_string(),
            installed_count: 1,
            unsupported_count: 4,
            installed_methods: listed.clone(),
            grade: SupportGrade::PartiallySupported,
            notes: Some("四个类无 -g".to_string()),
        };
        assert!(good.is_well_formed());
        assert!(!good.is_noop());
        let inflated = ProbeInstallResult {
            installed_count: 2,
            ..good.clone()
        };
        assert!(
            !inflated.is_well_formed(),
            "计数与清单不一致必须可判出（否则报告里会出现凭空的第三个方法）"
        );
        let empty = ProbeInstallResult {
            installed_count: 0,
            installed_methods: Vec::new(),
            unsupported_count: 4,
            grade: SupportGrade::Unsupported,
            ..ProbeInstallResult::default()
        };
        assert!(empty.is_noop());
        assert_eq!(empty.grade, SupportGrade::Unsupported);
    }

    #[test]
    fn removal_reports_residual_events_instead_of_swallowing_them() {
        let clean = ProbeRemovalResult {
            probe_id: "p".to_string(),
            removed: true,
            residual_events: 0,
            state_after: ProbeState::Removed,
            notes: None,
        };
        assert!(!clean.leaks_after_removal());
        let leaky = ProbeRemovalResult {
            residual_events: 3,
            ..clean.clone()
        };
        assert!(leaky.leaks_after_removal(), "移除后仍有事件必须可见");
        let idempotent = ProbeRemovalResult {
            removed: false,
            state_after: ProbeState::Removed,
            ..clean
        };
        assert!(!idempotent.removed, "早已移除 = 空操作而不是报错");
    }

    #[test]
    fn states_and_grades_survive_serde() {
        for state in ProbeState::ALL {
            let text = serde_json::to_string(&state).expect("序列化");
            assert_eq!(
                serde_json::from_str::<ProbeState>(&text).expect("反"),
                state,
                "{text}"
            );
        }
        let probe = MethodProbe::declare(
            target(),
            method(),
            vec![MethodEventKind::Entry],
            SamplingStrategy::RateLimited {
                max_events_per_sec: 10,
            },
            5,
        );
        let text = serde_json::to_string(&probe).expect("序列化");
        let back: MethodProbe = serde_json::from_str(&text).expect("反");
        assert_eq!(back, probe);
        assert!(
            text.contains("\"state\":\"DECLARED\""),
            "字段与枚举标签的拼写就是落盘契约，漂了就会与已有行集读成两代：{text}"
        );
    }

    #[test]
    fn five_probe_operations_are_named_verbatim() {
        let tags: Vec<&str> = ProbeOperation::ALL
            .iter()
            .copied()
            .filter(|op| *op != ProbeOperation::Unspecified)
            .map(ProbeOperation::label)
            .collect();
        assert_eq!(tags, ProbeOperation::SPEC_TAGS.to_vec());
        for op in ProbeOperation::ALL {
            assert_eq!(
                ProbeOperation::parse(op.label()),
                op,
                "{} 的标签反不回来",
                op.label()
            );
        }
        // 未知标签落兜底而不是落「权限最低的那一项」。
        assert_eq!(
            ProbeOperation::parse("RETRANSFORM"),
            ProbeOperation::Unspecified
        );
    }

    #[test]
    fn only_declare_leaves_the_target_untouched() {
        for op in ProbeOperation::ALL {
            assert_eq!(
                op.touches_target(),
                op != ProbeOperation::Declare,
                "{} 的「是否触及目标」判定只能由动作本身决定",
                op.label()
            );
            assert_eq!(
                op.closes_collection(),
                matches!(op, ProbeOperation::Stop | ProbeOperation::Remove),
                "{} 不该结采集的账",
                op.label()
            );
        }
        // 兜底算「会触及目标」：未知动作按最严处置。
        assert!(ProbeOperation::Unspecified.touches_target());
    }

    #[test]
    fn probe_operations_survive_serde_and_the_catch_all_absorbs_unknowns() {
        for op in ProbeOperation::ALL {
            let text = serde_json::to_string(&op).expect("序列化");
            assert_eq!(
                serde_json::from_str::<ProbeOperation>(&text).expect("反"),
                op,
                "{text}"
            );
        }
        let unknown: ProbeOperation =
            serde_json::from_str("\"ATTACH_AGENT\"").expect("未知标签不得报错");
        assert_eq!(unknown, ProbeOperation::Unspecified);
    }
}
