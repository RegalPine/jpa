//! `diagnostics::audit::probe_audit` —— 探针操作审计（`JPA-05-002 §18.1` 的第十实体
//! `ProbeAudit`、§17.5 的十项记录要求、§17.2 的八项禁止采集）。
//!
//! # 与 `policy::security` 的分工（不重复造审计）
//!
//! [`crate::policy::security`] 已经落**闸门那一条**事件：决策链（`event_from_decision`）
//! 与八要素结论。本模块落的是**每一次探针操作**那一条：§17.5 把「安装时间」与
//! 「撤销时间」分成两个字段，就等于规定审计的粒度是「探针的一次动作」而不是
//! 「一次闸门判定」。两者靠 `AuditRef` 的两个字段回指：
//!
//! | 字段 | 指向 |
//! |---|---|
//! | `event_ref` | 本模块产出的操作记录 |
//! | `decision_ref` | `policy::security` 产出的决策记录 |
//!
//! 于是「为什么允许」与「实际做了什么」是链上两条独立可验的记录，
//! 不会出现「用结论冒充过程」。
//!
//! # 十项不是十条注释，而是一张必填表
//!
//! [`ProbeAudit::missing_fields`] 按操作类型返回**缺哪几项**，[`ProbeAuditLedger::record`]
//! 缺项即拒收并进隔离区（[`ProbeAuditLedger::quarantined`]）。为什么不是「齐了才让构造」：
//! 构造期拿不到的信息确实存在（`Declare` 时还没有安装时间），
//! 强制填就等于逼调用方写一个假时间戳——审计里最坏的缺陷正是「看起来合法的假记录」。
//!
//! 必填表按操作收紧（[`ProbeAudit::required_fields`]）：`Stop`/`Remove` 是**结账点**，
//! 「采集开销」与「事件丢弃量」在这两步之后不可能再不知道，此时仍留空就是失职；
//! 而 `Install` 时留空是合法的。把两者压成同一条规则，要么放过漏账、要么逼出伪造。
//!
//! # 未测量 ≠ 测得为零
//!
//! [`CollectionOverhead`] 与「事件丢弃量」全部是 `Option`，语义与
//! `domain::diagnostic::TargetImpact` 的字段注释同源：`None` 是「没测」，`Some(0)` 是
//! 「测了，是零」。把「没测」写成 0，报告里就会出现一次**从未被证实的零开销结论**——
//! 而 §17.5 第 8 项存在的唯一理由就是让读者能判断这条结论有没有依据。
//!
//! # §17.2 的八项是两道闸，不是一句声明
//!
//! 第一道是**结构性的**：本类型没有任何能装下参数值、返回值、对象内容、请求正文的字段
//! （`no_prohibited_field_exists_anywhere_in_the_shape` 用例把这一点钉在序列化结果上）。
//! 第二道是**入口性的**：[`authorize_capture`] 把「想采什么」变成一个显式请求，
//! 未授予 `METHOD_TRACE_SENSITIVE` 即拒（§17.3 末句：敏感权限必须独立管理）。
//! 其中认证令牌 / 密码 / 敏感异常消息 / 用户个人信息四项**任何授权都不放行**——
//! 审计链是哈希链，一条记录写进去就删不掉（删一条即断链），
//! 所以凭证与 PII 的「事后删除」承诺不成立，只能事前拒绝。

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use jpa_audit::event::{
    AuditErrorInfo, AuthorizationContext, DataClassification, OperationParameters,
};
use jpa_audit::{AuditAction, AuditEvent, AuditOutcome, CriticalOperation, SecuredAuditLog};
use jpa_domain::diagnostic::{AuditRef, AuthorizationRef, TargetImpact};
use jpa_kernel::{EventId, ExitCode, TaskId, Timestamp};

use crate::policy::{required_permission, sensitive_authorized, TracePermission};
use crate::probe::{
    MethodEventKind, MethodProbe, ProbeId, ProbeInstallResult, ProbeOperation, ProbeRemovalResult,
    SamplingStrategy,
};

/// §17.5 十项的落盘词表（逐项对应原文顺序）。
pub const PROBE_AUDIT_FIELDS: [&str; 10] = [
    "OPERATOR",
    "TARGET_JVM",
    "TARGET_METHOD",
    "PROBE_CONFIG",
    "AUTHORIZATION",
    "INSTALL_TIME",
    "REMOVAL_TIME",
    "COLLECTION_OVERHEAD",
    "DROPPED_EVENT_COUNT",
    "FAILURE_REASON",
];

/// §17.5 点名的记录项条数（守护用例引用它，不在测试里写死 10）。
pub const AUDIT_FIELD_COUNT: usize = PROBE_AUDIT_FIELDS.len();

/// 第十一项：`TargetImpact` 记录。
///
/// 它**不在** §17.5 的十项里，但 `JPA-05-001 §4.8` 要求高风险操作的影响评估可回查，
/// 而 P7 的验收口径是「全部操作有审计记录与 TargetImpact 记录」。于是它作为
/// 一条**附加必填**参与 [`ProbeAudit::missing_fields`]，并用独立标签与十项区分——
/// 混进十项会让「§17.5 十项齐了」这个断言失去对账价值。
pub const IMPACT_FIELD_TAG: &str = "TARGET_IMPACT";

/// §17.2 八项禁止默认采集的落盘词表（逐项对应原文顺序）。
pub const PROHIBITED_CAPTURE_ITEMS: [&str; 8] = [
    "METHOD_ARGUMENTS",
    "RETURN_VALUES",
    "FULL_OBJECT_CONTENT",
    "REQUEST_BODY",
    "AUTH_TOKENS",
    "PASSWORDS",
    "SENSITIVE_EXCEPTION_MESSAGES",
    "PERSONAL_DATA",
];

/// §17.1 的默认采集范围（六项）。
///
/// 与 §17.2 的关系是「默认只采这六类」+「那八类不得默认采」，两侧都不省略：
/// 只写禁止清单会让人以为「没禁的都能采」，而本层的采集面**只**由这份白名单界定。
pub const DEFAULT_COLLECTION_SCOPE: [&str; 6] = [
    "METHOD_IDENTITY",
    "INVOCATION_RELATION",
    "TIMING",
    "EXECUTION_STATE",
    "THREAD_IDENTITY",
    "ALLOWED_TRACE_CONTEXT",
];

/// §17.2 的单项。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CaptureItem {
    /// 方法参数
    MethodArguments,
    /// 返回值
    ReturnValues,
    /// 完整对象内容
    FullObjectContent,
    /// 请求正文
    RequestBody,
    /// 认证令牌
    AuthTokens,
    /// 密码
    Passwords,
    /// 敏感异常消息
    SensitiveExceptionMessages,
    /// 用户个人信息
    PersonalData,
    /// 未归类兜底：不得拿它冒充前八项
    #[default]
    #[serde(other)]
    Unspecified,
}

impl CaptureItem {
    /// 全 list（9 值 = §17.2 八项 + 兜底）。
    pub const ALL: [CaptureItem; 9] = [
        CaptureItem::MethodArguments,
        CaptureItem::ReturnValues,
        CaptureItem::FullObjectContent,
        CaptureItem::RequestBody,
        CaptureItem::AuthTokens,
        CaptureItem::Passwords,
        CaptureItem::SensitiveExceptionMessages,
        CaptureItem::PersonalData,
        CaptureItem::Unspecified,
    ];

    /// §17.2 的八项词表（不含兜底）。
    pub const SPEC_TAGS: [&str; 8] = PROHIBITED_CAPTURE_ITEMS;

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            CaptureItem::MethodArguments => "METHOD_ARGUMENTS",
            CaptureItem::ReturnValues => "RETURN_VALUES",
            CaptureItem::FullObjectContent => "FULL_OBJECT_CONTENT",
            CaptureItem::RequestBody => "REQUEST_BODY",
            CaptureItem::AuthTokens => "AUTH_TOKENS",
            CaptureItem::Passwords => "PASSWORDS",
            CaptureItem::SensitiveExceptionMessages => "SENSITIVE_EXCEPTION_MESSAGES",
            CaptureItem::PersonalData => "PERSONAL_DATA",
            CaptureItem::Unspecified => "UNSPECIFIED",
        }
    }

    /// 反查标签；未知标签落兜底而不是落「第一项」（第一项是**可授权**的，
    /// 把未知项当成它就会让一个未登记的采集面拿到放行）。
    pub fn parse(text: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|item| item.label() == text)
            .unwrap_or(CaptureItem::Unspecified)
    }

    /// 拒绝档位（见文件头「两道闸」）。兜底按最严档处置。
    #[must_use]
    pub const fn tier(self) -> CaptureTier {
        match self {
            CaptureItem::MethodArguments
            | CaptureItem::ReturnValues
            | CaptureItem::FullObjectContent
            | CaptureItem::RequestBody => CaptureTier::Authorizable,
            CaptureItem::AuthTokens
            | CaptureItem::Passwords
            | CaptureItem::SensitiveExceptionMessages
            | CaptureItem::PersonalData
            | CaptureItem::Unspecified => CaptureTier::Prohibited,
        }
    }
}

/// 禁止采集项的拒绝档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureTier {
    /// 显式授予 `METHOD_TRACE_SENSITIVE` 后可采（且仍受 §17.5 审计与保留期约束）
    Authorizable,
    /// 无条件拒绝：进链即不可撤回
    Prohibited,
}

/// 一次「想多采什么」的显式请求（§17.2 的八位开关，默认全 false = §17.1 默认采集）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CaptureRequest {
    /// 方法参数
    pub method_arguments: bool,
    /// 返回值
    pub return_values: bool,
    /// 完整对象内容
    pub full_object_content: bool,
    /// 请求正文
    pub request_body: bool,
    /// 认证令牌
    pub auth_tokens: bool,
    /// 密码
    pub passwords: bool,
    /// 敏感异常消息
    pub sensitive_exception_messages: bool,
    /// 用户个人信息
    pub personal_data: bool,
}

impl CaptureRequest {
    /// 被请求的项（按 §17.2 词表顺序，不受结构体赋值顺序影响）。
    #[must_use]
    pub fn requested(&self) -> Vec<CaptureItem> {
        let flags = [
            (self.method_arguments, CaptureItem::MethodArguments),
            (self.return_values, CaptureItem::ReturnValues),
            (self.full_object_content, CaptureItem::FullObjectContent),
            (self.request_body, CaptureItem::RequestBody),
            (self.auth_tokens, CaptureItem::AuthTokens),
            (self.passwords, CaptureItem::Passwords),
            (
                self.sensitive_exception_messages,
                CaptureItem::SensitiveExceptionMessages,
            ),
            (self.personal_data, CaptureItem::PersonalData),
        ];
        flags
            .into_iter()
            .filter(|(enabled, _)| *enabled)
            .map(|(_, item)| item)
            .collect()
    }

    /// 是否就是 §17.1 的默认采集范围（八位全 false）。
    #[must_use]
    pub const fn is_default_scope(&self) -> bool {
        !self.method_arguments
            && !self.return_values
            && !self.full_object_content
            && !self.request_body
            && !self.auth_tokens
            && !self.passwords
            && !self.sensitive_exception_messages
            && !self.personal_data
    }
}

/// 单项采集请求的拒绝理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureRefusal {
    /// 命中无条件禁止档
    Never {
        /// 哪一项
        item: CaptureItem,
    },
    /// 可授权但没拿到 §17.3 的独立敏感权限
    NeedsSensitive {
        /// 哪一项
        item: CaptureItem,
    },
    /// 请求了本层不认识的采集面
    Unrecognized {
        /// 兜底档位命中的原始标签
        item: CaptureItem,
    },
}

impl CaptureRefusal {
    /// 被拒的项。
    #[must_use]
    pub const fn item(&self) -> CaptureItem {
        match self {
            CaptureRefusal::Never { item }
            | CaptureRefusal::NeedsSensitive { item }
            | CaptureRefusal::Unrecognized { item } => *item,
        }
    }

    /// 拒绝理由文本（进审计 detail）。
    #[must_use]
    pub const fn reason(&self) -> &'static str {
        match self {
            CaptureRefusal::Never { .. } => "§17.2 无条件禁止采集",
            CaptureRefusal::NeedsSensitive { .. } => "缺 METHOD_TRACE_SENSITIVE 独立授权",
            CaptureRefusal::Unrecognized { .. } => "采集面无法识别",
        }
    }
}

/// 已放行的采集面。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CaptureGrant {
    /// 允许采集的 §17.2 项（可授权档）
    pub items: Vec<CaptureItem>,
}

impl CaptureGrant {
    /// 是否只有 §17.1 的默认范围（没有任何额外采集面）。
    ///
    /// 不做成 `const fn`：`Vec::is_empty` 进 `const` 要 Rust 1.87，而本仓 MSRV 是 1.85，
    /// 且两个调用点都是运行时判定，没有 const 需求。
    #[must_use]
    pub fn is_default_only(&self) -> bool {
        self.items.is_empty()
    }
}

/// 核对一次采集请求（§17.2 的两道闸 + §17.3 的独立权限）。
///
/// 返回**全部**拒绝理由而不是第一个：调用方要能在一次答复里看清「哪些永远不行、
/// 哪些补个授权就行」，逐条试探只会把一次拒绝拆成八次。
pub fn authorize_capture(
    request: &CaptureRequest,
    granted: &[TracePermission],
) -> Result<CaptureGrant, Vec<CaptureRefusal>> {
    let mut allowed = Vec::new();
    let mut refusals = Vec::new();
    let sensitive = sensitive_authorized(granted);
    for item in request.requested() {
        match item.tier() {
            CaptureTier::Prohibited => refusals.push(CaptureRefusal::Never { item }),
            CaptureTier::Authorizable if !sensitive => {
                refusals.push(CaptureRefusal::NeedsSensitive { item });
            }
            CaptureTier::Authorizable => allowed.push(item),
        }
    }
    if refusals.is_empty() {
        Ok(CaptureGrant { items: allowed })
    } else {
        Err(refusals)
    }
}

/// 采集开销（§17.5 第 8 项）。
///
/// 这四个维度是「对被追方法所在目标 JVM 的额外负担」，不是审计侧自身的资源账：
/// `jpa_audit::event::AuditResourceUsage` 记的是**本次操作**消耗了多少 CPU/内存/磁盘，
/// 两者度量对象不同，与 `ImpactSeverity` 不复用 `RiskLevel` 是同一条裁定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CollectionOverhead {
    /// 单次调用新增微秒（`None` = 未测）
    pub added_micros_per_invocation: Option<u64>,
    /// 探针侧缓冲峰值字节（`None` = 未测）
    pub peak_buffer_bytes: Option<u64>,
    /// 观测到的事件速率（条/秒，`None` = 未测）
    pub events_per_second: Option<u64>,
    /// 触发重转换（retransform）次数（`None` = 未测）
    pub retransform_count: Option<u64>,
}

impl CollectionOverhead {
    /// 四个维度的标签。
    pub const DIMENSIONS: [&str; 4] = [
        "ADDED_MICROS_PER_INVOCATION",
        "PEAK_BUFFER_BYTES",
        "EVENTS_PER_SECOND",
        "RETRANSFORM_COUNT",
    ];

    /// 全维度未测（**不是**「开销为零」）。
    #[must_use]
    pub const fn unmeasured() -> Self {
        Self {
            added_micros_per_invocation: None,
            peak_buffer_bytes: None,
            events_per_second: None,
            retransform_count: None,
        }
    }

    /// 是否至少测到一个维度（一个都没有 = 没有开销结论可写）。
    #[must_use]
    pub fn is_measured(&self) -> bool {
        self.measured_count() > 0
    }

    /// 已测维度数。
    #[must_use]
    pub fn measured_count(&self) -> usize {
        [
            self.added_micros_per_invocation,
            self.peak_buffer_bytes,
            self.events_per_second,
            self.retransform_count,
        ]
        .into_iter()
        .filter(Option::is_some)
        .count()
    }

    /// 未测维度（报告必须逐维说明，不得只报已测的那几项）。
    #[must_use]
    pub fn missing_dimensions(&self) -> Vec<&'static str> {
        let pairs = [
            (self.added_micros_per_invocation, Self::DIMENSIONS[0]),
            (self.peak_buffer_bytes, Self::DIMENSIONS[1]),
            (self.events_per_second, Self::DIMENSIONS[2]),
            (self.retransform_count, Self::DIMENSIONS[3]),
        ];
        pairs
            .into_iter()
            .filter(|(value, _)| value.is_none())
            .map(|(_, label)| label)
            .collect()
    }

    /// 是否「每个测过的维度都测得为零」。
    ///
    /// 注意这**不等于**零开销：未测维度依然存在。把它读成「开销为零」正是本类型
    /// 存在的原因，所以判定名里带 `partial`。
    #[must_use]
    pub fn is_zero_where_measured(&self) -> bool {
        self.is_measured()
            && [
                self.added_micros_per_invocation.unwrap_or(0),
                self.peak_buffer_bytes.unwrap_or(0),
                self.events_per_second.unwrap_or(0),
                self.retransform_count.unwrap_or(0),
            ]
            .into_iter()
            .all(|value| value == 0)
    }

    /// 一行摘要（未测维度写成 `UNMEASURED` 而不是省掉）。
    #[must_use]
    pub fn describe(&self) -> String {
        let slot = |value: Option<u64>| match value {
            Some(number) => number.to_string(),
            None => "UNMEASURED".to_string(),
        };
        format!(
            "added_us={} buffer={} rate={} retransform={}",
            slot(self.added_micros_per_invocation),
            slot(self.peak_buffer_bytes),
            slot(self.events_per_second),
            slot(self.retransform_count)
        )
    }
}

/// 探针配置快照（§17.5 第 4 项）。
///
/// 快照而不是引用：事后改策略或改探针不得改写历史审计行的判定依据
/// （`domain::diagnostic::AuthorizationRef::policy_version` 的同一纪律）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProbeConfigRecord {
    /// 采样策略描述（不是 `{:?}`：Debug 格式不是稳定的落盘契约）
    pub sampling: String,
    /// 策略声明的速率上界（`None` = 该形态不带速率语义）
    pub rate_ceiling: Option<u64>,
    /// 是否为有界策略（`All`/`Unspecified` 为 false）
    pub bounded: bool,
    /// 请求的事件类别标签（§20.1 的 ENTRY/EXIT/EXCEPTION）
    pub event_kinds: Vec<String>,
    /// 支持度档位标签
    pub grade: String,
    /// 实际装载方法数（`None` = 还没走到装载回执）
    pub installed_methods: Option<u64>,
    /// 因无调试信息被判不支持的方法数（`None` = 同上）
    pub unsupported_methods: Option<u64>,
    /// 是否显式拿到 §17.3 的敏感权限（快照，便于回查「当时批了什么」）
    pub sensitive_granted: bool,
}

impl ProbeConfigRecord {
    /// 由探针声明构造快照（装载回执字段留空）。
    #[must_use]
    pub fn from_probe(probe: &MethodProbe, granted: &[TracePermission]) -> Self {
        Self {
            sampling: describe_sampling(probe.sampling),
            rate_ceiling: probe.sampling.rate_ceiling(),
            bounded: probe.sampling.is_bounded(),
            event_kinds: probe
                .events
                .iter()
                .copied()
                .map(MethodEventKind::label)
                .map(str::to_string)
                .collect(),
            grade: probe.grade.label().to_string(),
            installed_methods: None,
            unsupported_methods: None,
            sensitive_granted: sensitive_authorized(granted),
        }
    }

    /// 回填装载回执。只接受自洽的回执：`installed_count` 与清单条数不符时
    /// **不回填**，因为一条对不上的快照比一条空的快照更有害（它会通过必填检查）。
    pub fn apply_install(&mut self, result: &ProbeInstallResult) -> bool {
        if !result.is_well_formed() {
            return false;
        }
        self.installed_methods = Some(result.installed_count);
        self.unsupported_methods = Some(result.unsupported_count);
        self.grade = result.grade.label().to_string();
        true
    }

    /// 配置快照是否已成形（能回答「当时追的是什么」）。
    #[must_use]
    pub fn is_populated(&self) -> bool {
        !self.sampling.is_empty() && !self.grade.is_empty()
    }

    /// 写进审计的 `Operation Parameters`（§6.4 的写入即拦截在这里生效）。
    #[must_use]
    pub fn to_parameters(&self) -> OperationParameters {
        let mut parameters = OperationParameters::new();
        parameters.insert("sampling", self.sampling.clone());
        parameters.insert(
            "rate_ceiling",
            self.rate_ceiling
                .map(|value| value.to_string())
                .unwrap_or_else(|| "UNBOUNDED_BY_STRATEGY".to_string()),
        );
        parameters.insert("bounded", self.bounded.to_string());
        parameters.insert("event_kinds", self.event_kinds.join(","));
        parameters.insert("grade", self.grade.clone());
        parameters.insert(
            "installed_methods",
            self.installed_methods
                .map(|value| value.to_string())
                .unwrap_or_else(|| "UNSET".to_string()),
        );
        parameters.insert(
            "unsupported_methods",
            self.unsupported_methods
                .map(|value| value.to_string())
                .unwrap_or_else(|| "UNSET".to_string()),
        );
        parameters.insert("sensitive_granted", self.sensitive_granted.to_string());
        parameters
    }
}

/// 采样策略的可审计文本。
///
/// 为什么不用 `format!("{:?}", strategy)`：Debug 输出会带上 `SamplingStrategy::` 前缀
/// 且随重构漂移，而这一串要进审计链当历史证据。
#[must_use]
pub fn describe_sampling(strategy: SamplingStrategy) -> String {
    match strategy {
        SamplingStrategy::All => "ALL".to_string(),
        SamplingStrategy::RateLimited { max_events_per_sec } => {
            format!("RATE_LIMITED:{max_events_per_sec}")
        }
        SamplingStrategy::CountSampled { every_n } => format!("COUNT_SAMPLED:{every_n}"),
        SamplingStrategy::Unspecified => "UNSPECIFIED".to_string(),
    }
}

/// 一次探针操作的审计记录（§18.1 `ProbeAudit`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeAudit {
    /// 本记录的身份（`open` 时一次定死）。
    ///
    /// 为什么不是「转成 `AuditEvent` 时现取一个 UUID」：同一条操作被重渲染（重试落链、
    /// 事后补审计）就会得到两个身份，§16.5 的「重复 event_id 直接拒收」就再也拦不住重放。
    pub event_id: EventId,
    /// 操作类型（§19.3 五动作 + 兜底）
    pub operation: ProbeOperation,
    /// 探针标识
    pub probe_id: ProbeId,
    /// 关联诊断任务（`None` = 单探针操作，不挂在任何任务上）
    pub task_id: Option<TaskId>,
    /// 1. 操作人（构造时即脱敏）
    pub operator: String,
    /// 2. 目标 JVM（`JvmTarget::audit_key()` 形状）
    pub target: String,
    /// 3. 目标方法（`类#名+描述符`，可采信身份由 selector 保证）
    pub target_method: String,
    /// 4. 探针配置快照
    pub config: ProbeConfigRecord,
    /// 5. 授权信息
    pub authorization: AuthorizationRef,
    /// 6. 安装时间（墙上时钟毫秒；`None` = 尚未安装或本次未装）
    pub installed_at_millis: Option<i64>,
    /// 7. 撤销时间（`None` = 尚未撤销）
    pub removed_at_millis: Option<i64>,
    /// 8. 采集开销（`None` = 未测）
    pub overhead: Option<CollectionOverhead>,
    /// 9. 事件丢弃量（`None` = 未测，**不是** 零）
    pub dropped_events: Option<u64>,
    /// 10. 失败原因
    pub failure: Option<AuditErrorInfo>,
    /// 附加：目标影响记录（§4.8 + P7 验收口径，标签 [`IMPACT_FIELD_TAG`]）
    pub impact: Option<TargetImpact>,
    /// 操作结果
    pub outcome: AuditOutcome,
    /// 实际被授权采集的额外项（空 = 只采 §17.1 默认范围）
    pub captured: Vec<CaptureItem>,
    /// 记录时刻（墙上时钟毫秒）
    pub recorded_at_millis: i64,
    /// 人读说明（构造时即脱敏）
    pub note: Option<String>,
}

/// 授权引用的一行摘要。
///
/// 为什么不是 [`AuthorizationRef`] 上的 inherent 方法：它是 `jpa-domain` 的类型，
/// 在本 crate 加 inherent impl 编译不过（E0116）；而给一个 foreign 类型
/// 静默地塑上「审计口径的语义」本来就不合适——本 crate 的四个档只服务
/// 本模块的 detail 行，叫名就该显式。
#[must_use]
pub fn authorization_label(authorization: &AuthorizationRef) -> &'static str {
    match (
        authorization.token_ref.is_some(),
        authorization.approval_ref.is_some(),
    ) {
        (true, true) => "TOKEN+APPROVAL",
        (true, false) => "TOKEN",
        (false, true) => "APPROVAL",
        (false, false) => "NONE",
    }
}

impl ProbeAudit {
    /// 由探针声明开一条记录（字段 1~4 当场落定，5~10 待操作结果回填）。
    #[must_use]
    pub fn open(
        operation: ProbeOperation,
        probe: &MethodProbe,
        operator: &str,
        granted: &[TracePermission],
        now_millis: i64,
    ) -> Self {
        let method = &probe.method;
        Self {
            event_id: EventId::new(),
            operation,
            probe_id: probe.id.clone(),
            task_id: None,
            operator: jpa_kernel::sanitize_diagnostic_value(operator),
            target: probe.target.audit_key(),
            target_method: format!(
                "{}#{}{}",
                method.class_identity.internal_name,
                method.name,
                method.descriptor.clone().unwrap_or_default()
            ),
            config: ProbeConfigRecord::from_probe(probe, granted),
            authorization: AuthorizationRef::pending(),
            installed_at_millis: None,
            removed_at_millis: None,
            overhead: None,
            dropped_events: None,
            failure: None,
            impact: None,
            outcome: AuditOutcome::Unknown,
            captured: Vec::new(),
            recorded_at_millis: now_millis,
            note: None,
        }
    }

    /// 本条记录按操作类型**应当**具备的记录项标签。
    #[must_use]
    pub fn required_fields(&self) -> Vec<&'static str> {
        let mut required = PROBE_AUDIT_FIELDS[..5].to_vec();
        let succeeded = matches!(
            self.outcome,
            AuditOutcome::Allowed | AuditOutcome::PartiallyAllowed
        );
        let failed = matches!(
            self.outcome,
            AuditOutcome::Failed
                | AuditOutcome::Denied
                | AuditOutcome::Cancelled
                | AuditOutcome::Timeout
        );
        // 安装时间：Declare 还没装；Install 只在真装上之后才有；其余动作必然装过。
        if !matches!(self.operation, ProbeOperation::Declare)
            && (!matches!(self.operation, ProbeOperation::Install) || succeeded)
        {
            required.push(PROBE_AUDIT_FIELDS[5]);
        }
        if matches!(self.operation, ProbeOperation::Remove) && succeeded {
            required.push(PROBE_AUDIT_FIELDS[6]);
        }
        // Stop / Remove 是结账点：开销与丢弃量此时不可能不可知。
        if self.operation.closes_collection() && succeeded {
            required.push(PROBE_AUDIT_FIELDS[7]);
            required.push(PROBE_AUDIT_FIELDS[8]);
        }
        if failed {
            required.push(PROBE_AUDIT_FIELDS[9]);
        }
        if self.operation.touches_target() {
            required.push(IMPACT_FIELD_TAG);
        }
        required
    }

    /// 回填装载结果（§19.3 `install` 的回执）。
    ///
    /// 回执不自洽（声称装了 3 个但清单只有 2 条）时不回填并返回 `false`：
    /// 一条带着假数字的安装记录会直接通过 §17.5 的必填检查，而一条空的记录
    /// 会被台账拒收——后者才是想要的失败方式。
    pub fn apply_install(&mut self, result: &ProbeInstallResult, now_millis: i64) -> bool {
        if !self.config.apply_install(result) {
            self.append_note("install=REFUSED_WELL_FORMEDNESS");
            return false;
        }
        self.installed_at_millis = Some(now_millis);
        true
    }

    /// 回填撤销结果（§19.3 `remove` 的回执）。
    ///
    /// `residual_events` 不并入 [`Self::dropped_events`]：「移除后仍报出的事件」
    /// 与「主动丢弃的事件」是两个事实，加在一起就谁也回查不了；它进 `note`
    /// 而不是被丢掉——`ProbeRemovalResult::leaks_after_removal` 存在的意义就是残留可见。
    pub fn apply_removal(&mut self, result: &ProbeRemovalResult, now_millis: i64) {
        if result.removed {
            self.removed_at_millis = Some(now_millis);
        } else {
            // 幂等空操作（早已移除）：不记撤销时间，因为本次什么都没做。
            self.append_note("remove=IDEMPOTENT_NOOP");
        }
        if result.residual_events > 0 {
            self.append_note(&format!("residual_events={}", result.residual_events));
        }
    }

    /// 追加一段说明（逐段脱敏，拼接后仍受长度截断保护）。
    fn append_note(&mut self, text: &str) {
        let merged = match &self.note {
            Some(existing) => format!("{existing} {text}"),
            None => text.to_string(),
        };
        self.note = Some(jpa_kernel::sanitize_diagnostic_value(&merged));
    }

    /// 某个标签在本记录里是否已有值。
    #[must_use]
    pub fn is_field_present(&self, field: &str) -> bool {
        match field {
            "OPERATOR" => !self.operator.is_empty(),
            "TARGET_JVM" => !self.target.is_empty(),
            "TARGET_METHOD" => !self.target_method.is_empty(),
            "PROBE_CONFIG" => self.config.is_populated(),
            // §17.5 的「授权信息」在拒绝场景下**本来就没有**：`AuthorizationRef`
            // 的注释已经裁定过「要求非空会迫使写侧编一个 ID」，所以「被拒」+
            // 「空白引用」是完整答案，而不是缺项。
            "AUTHORIZATION" => self.authorization.is_granted() || self.outcome.needs_attention(),
            "INSTALL_TIME" => self.installed_at_millis.is_some(),
            "REMOVAL_TIME" => self.removed_at_millis.is_some(),
            "COLLECTION_OVERHEAD" => self.overhead.is_some_and(|item| item.is_measured()),
            "DROPPED_EVENT_COUNT" => self.dropped_events.is_some(),
            "FAILURE_REASON" => self.failure.is_some(),
            IMPACT_FIELD_TAG => self
                .impact
                .as_ref()
                .is_some_and(jpa_domain::diagnostic::TargetImpact::is_evaluated),
            _ => false,
        }
    }

    /// 缺哪几项（空 = 完整）。未识别的标签永远不会被算作「已有」，因此加了一条
    /// 新必填项而忘了实现判定，这里会显式报缺而不是静默通过。
    #[must_use]
    pub fn missing_fields(&self) -> Vec<&'static str> {
        self.required_fields()
            .into_iter()
            .filter(|field| !self.is_field_present(field))
            .collect()
    }

    /// 是否可直接入台账。
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.missing_fields().is_empty()
    }

    /// §17.5 十项是否**全部**有值（不看操作类型豁免，供跨记录统计用）。
    #[must_use]
    pub fn carries_all_ten_fields(&self) -> bool {
        PROBE_AUDIT_FIELDS
            .iter()
            .all(|field| self.is_field_present(field))
    }

    /// 回填授权引用。
    pub fn with_authorization(mut self, authorization: AuthorizationRef) -> Self {
        self.authorization = authorization;
        self
    }

    /// 回填任务标识。
    pub fn with_task(mut self, task_id: TaskId) -> Self {
        self.task_id = Some(task_id);
        self
    }

    /// 回填目标影响（只在评估完成时接受，未评估的影响记录没有回查价值）。
    pub fn with_impact(mut self, impact: TargetImpact) -> Self {
        self.impact = Some(impact);
        self
    }

    /// 回填说明（脱敏后存储）。
    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(jpa_kernel::sanitize_diagnostic_value(&note.into()));
        self
    }

    /// 一行摘要（进审计 `detail`）。
    #[must_use]
    pub fn detail_line(&self) -> String {
        let overhead = match self.overhead {
            Some(item) => item.describe(),
            None => "overhead=UNMEASURED".to_string(),
        };
        let dropped = match self.dropped_events {
            Some(count) => format!("dropped={count}"),
            None => "dropped=UNMEASURED".to_string(),
        };
        let captured = if self.captured.is_empty() {
            "DEFAULT_SCOPE".to_string()
        } else {
            self.captured
                .iter()
                .copied()
                .map(CaptureItem::label)
                .collect::<Vec<_>>()
                .join(",")
        };
        let mut line = format!(
            "{} {} probe={} operator={} target={} method={} config={} authorization={} installed={} removed={} {overhead} {dropped} captured={captured} outcome={}",
            self.operation.label(),
            required_permission(self.operation).label(),
            self.probe_id,
            self.operator,
            self.target,
            self.target_method,
            self.config.sampling,
            authorization_label(&self.authorization),
            self.installed_at_millis
                .map(|value| value.to_string())
                .unwrap_or_else(|| "UNSET".to_string()),
            self.removed_at_millis
                .map(|value| value.to_string())
                .unwrap_or_else(|| "UNSET".to_string()),
            self.outcome.label(),
        );
        if let Some(failure) = &self.failure {
            line.push_str(&format!(
                " failure={}@{}",
                failure.code, failure.failure_stage
            ));
        }
        if let Some(note) = &self.note {
            line.push_str(&format!(" note={note}"));
        }
        line
    }

    /// §9.1 授权上下文（把 `AuthorizationRef` 的三个引用摊成审计的十字段视图）。
    #[must_use]
    pub fn authorization_context(&self) -> AuthorizationContext {
        AuthorizationContext {
            subject: self.operator.clone(),
            target: self.target.clone(),
            operation: required_permission(self.operation).label().to_string(),
            scope: self.probe_id.to_string(),
            reason: "PROBE_LIFECYCLE".to_string(),
            granted_at_millis: self.installed_at_millis,
            valid_until_millis: None,
            revoked_at_millis: self.removed_at_millis,
            revoked_by: self.removed_at_millis.map(|_| self.operator.clone()),
            task_ref: self.task_id.map(|id| id.to_string()),
            approval_id: self.authorization.approval_ref.clone(),
        }
    }

    /// 转成 `audit` 的那一条记录（本模块**不自己实现**审计格式）。
    #[must_use]
    pub fn to_audit_event(&self) -> AuditEvent {
        let mut event = AuditEvent::new(
            self.operator.clone(),
            audit_action_of(self.operation),
            self.target.clone(),
            self.outcome,
        )
        .with_detail(self.detail_line())
        .with_parameters(self.config.to_parameters())
        .with_authorization(self.authorization_context())
        .with_occurred_at(Timestamp::from_unix_millis(self.recorded_at_millis))
        .with_classification(DataClassification::Internal)
        .with_exit_code(exit_code_of(self.outcome));
        // 身份由本记录持有而不是现取：见 [`Self::event_id`] 的注释。
        event.event_id = self.event_id;
        if let Some(task_id) = self.task_id {
            event = event.with_task(task_id);
        }
        if let Some(failure) = &self.failure {
            event = event.with_error(failure.clone());
        }
        event
    }
}

/// 探针操作 → 审计动作类别。
///
/// `Declare` 是 `ConfigChange`（只在本地登记，没碰目标），其余四项都是
/// `OnlineDiagnostic` —— 于是 [`jpa_audit::AuditAction::touches_target`] 自动成立，
/// 「探针操作是否算触及目标」这件事不需要在本层另立一套判据。
#[must_use]
pub fn audit_action_of(operation: ProbeOperation) -> AuditAction {
    match operation {
        ProbeOperation::Declare => AuditAction::ConfigChange,
        ProbeOperation::Install
        | ProbeOperation::Activate
        | ProbeOperation::Stop
        | ProbeOperation::Remove
        | ProbeOperation::Unspecified => AuditAction::OnlineDiagnostic,
    }
}

/// 审计结果 → CLI 退出码（拒绝与失败不能共用一个码，否则门禁面分不出「不该做」
/// 与「没做成」）。
#[must_use]
pub fn exit_code_of(outcome: AuditOutcome) -> ExitCode {
    match outcome {
        AuditOutcome::Allowed => ExitCode::Success,
        AuditOutcome::PartiallyAllowed => ExitCode::PartialSuccess,
        AuditOutcome::Denied => ExitCode::PolicyDenied,
        AuditOutcome::Cancelled => ExitCode::Cancelled,
        AuditOutcome::Timeout => ExitCode::Timeout,
        AuditOutcome::Failed => ExitCode::GeneralFailure,
        // 「结果无法确认」不是失败：给它 GeneralFailure 会把一次不确定的操作
        // 报成一次确定失败的操作。
        AuditOutcome::Unknown => ExitCode::UnknownState,
    }
}

/// 触及目标的操作在落链前必须过的关键操作闸门（§16.3）。
#[must_use]
pub fn critical_gate(operation: ProbeOperation) -> Option<CriticalOperation> {
    operation
        .touches_target()
        .then_some(CriticalOperation::DynamicProbeInstall)
}

/// 一条记录被拒收的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeAuditError {
    /// §17.5 必填项缺失（缺项清单原样交出，不合并成一句「记录不完整」）
    Incomplete {
        /// 缺的记录项标签
        missing: Vec<&'static str>,
    },
    /// 审计链本身不可用（§16.3 闸门拒绝，或写入失败）
    SinkRejected {
        /// 原因
        reason: String,
    },
}

impl ProbeAuditError {
    /// 是否属于「记录本身不完整」（与「基础设施故障」区分：前者要改代码，后者要修链路）。
    #[must_use]
    pub const fn is_incomplete(&self) -> bool {
        matches!(self, ProbeAuditError::Incomplete { .. })
    }
}

/// 被隔离的不完整记录（不得丢弃：丢弃会让「缺审计」这件事本身也没有审计）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantinedAudit {
    /// 原记录
    pub audit: ProbeAudit,
    /// 缺哪些记录项
    pub missing: Vec<&'static str>,
}

/// 探针操作台账：补齐「每一次操作都有一条可入链的记录」这件事的**可核对性**。
///
/// 两种形态：[`Self::local`] 只做完整性判定（离线、无审计链路时也必须能跑测试），
/// [`Self::chained`] 在完整性通过后真正落 `SecuredAuditLog`。落链失败同样进隔离区，
/// 于是「记录不完整」与「链路写不进去」在 [`Self::quarantined`] 里都能被看见，
/// 但前者是代码缺陷、后者是运维故障，[`ProbeAuditError`] 把两者分开。
#[derive(Default)]
pub struct ProbeAuditLedger {
    chain: Option<Arc<SecuredAuditLog>>,
    records: Vec<ProbeAudit>,
    quarantined: Vec<QuarantinedAudit>,
}

impl ProbeAuditLedger {
    /// 不落链的台账。
    #[must_use]
    pub fn local() -> Self {
        Self::default()
    }

    /// 落链的台账。
    #[must_use]
    pub fn chained(chain: Arc<SecuredAuditLog>) -> Self {
        Self {
            chain: Some(chain),
            records: Vec::new(),
            quarantined: Vec::new(),
        }
    }

    /// 已入账记录。
    #[must_use]
    pub fn records(&self) -> &[ProbeAudit] {
        &self.records
    }

    /// 被隔离的记录（含原因）。
    #[must_use]
    pub fn quarantined(&self) -> &[QuarantinedAudit] {
        &self.quarantined
    }

    /// 入账一条记录；不完整即拒（并把它留在隔离区里可见）。
    ///
    /// 台账与链的关系：[`Self::records`] 是**内存倒影**（供回查与「哪一步没记」对账），
    /// 链是**可验证存储**。两种形态都写倒影，否则挂上链之后
    /// [`Self::operations_of`] 与 [`Self::operations_missing_impact`] 就集体失效。
    pub fn record(&mut self, audit: ProbeAudit) -> Result<AuditRef, ProbeAuditError> {
        let missing = audit.missing_fields();
        if !missing.is_empty() {
            self.quarantined.push(QuarantinedAudit {
                audit,
                missing: missing.clone(),
            });
            return Err(ProbeAuditError::Incomplete { missing });
        }
        if let Some(chain) = self.chain.as_ref() {
            if let Some(gate) = critical_gate(audit.operation) {
                if let Err(error) = chain.ensure_can_start(gate) {
                    let reason = error.summary().to_string();
                    self.quarantined.push(QuarantinedAudit {
                        audit,
                        missing: Vec::new(),
                    });
                    return Err(ProbeAuditError::SinkRejected { reason });
                }
            }
            let event = audit.to_audit_event();
            if let Err(error) = chain.append(&event) {
                let reason = error.summary().to_string();
                self.quarantined.push(QuarantinedAudit {
                    audit,
                    missing: Vec::new(),
                });
                return Err(ProbeAuditError::SinkRejected { reason });
            }
        }
        let reference = AuditRef {
            event_ref: Some(audit.event_id.to_string()),
            decision_ref: None,
        };
        self.records.push(audit);
        Ok(reference)
    }

    /// 某个探针已入账的动作集合（按 §19.3 顺序去重）。
    #[must_use]
    pub fn operations_of(&self, probe_id: &ProbeId) -> Vec<ProbeOperation> {
        let mut seen: Vec<ProbeOperation> = Vec::new();
        for record in &self.records {
            if record.probe_id == *probe_id && !seen.contains(&record.operation) {
                seen.push(record.operation);
            }
        }
        seen
    }

    /// 期望的动作里还有哪些没有入账。
    #[must_use]
    pub fn operations_without_record(
        &self,
        probe_id: &ProbeId,
        expected: &[ProbeOperation],
    ) -> Vec<ProbeOperation> {
        let covered = self.operations_of(probe_id);
        expected
            .iter()
            .copied()
            .filter(|operation| !covered.contains(operation))
            .collect()
    }

    /// 触及目标却缺影响记录的操作（P7 验收口径「全部操作有审计与 TargetImpact 记录」）。
    #[must_use]
    pub fn operations_missing_impact(&self) -> Vec<(ProbeId, ProbeOperation)> {
        self.records
            .iter()
            .filter(|record| {
                record.operation.touches_target() && !record.is_field_present(IMPACT_FIELD_TAG)
            })
            .map(|record| (record.probe_id.clone(), record.operation))
            .collect()
    }

    /// 有没有「十项齐备」的记录（用于回答「本层能不能单独出具 §17.5 的完整清单」）。
    #[must_use]
    pub fn any_record_carries_all_ten(&self) -> bool {
        self.records.iter().any(ProbeAudit::carries_all_ten_fields)
    }

    /// 台账是否干净（无隔离记录）。
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.quarantined.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::ProbeState;
    use crate::target::JvmTarget;
    use jpa_audit::MemoryAuditSink;
    use jpa_domain::capability::SupportGrade;
    use jpa_domain::class::ClassIdentity;
    use jpa_domain::diagnostic::ImpactSeverity;
    use jpa_domain::method::MethodIdentity;
    use jpa_kernel::JvmInstanceId;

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
                jvm_instance_id: instance(),
                class_loader_id: None,
                internal_name: "com/example/OrderService".to_string(),
                definition_version: Some(1),
            },
            name: "createOrder".to_string(),
            descriptor: Some("(Lcom/example/Order;)V".to_string()),
        }
    }

    fn probe() -> MethodProbe {
        MethodProbe::declare(
            target(),
            method(),
            vec![MethodEventKind::Entry, MethodEventKind::Exit],
            SamplingStrategy::RateLimited {
                max_events_per_sec: 500,
            },
            10,
        )
    }

    /// 不含敏感权限的常规授权集。
    fn granted() -> Vec<TracePermission> {
        vec![
            TracePermission::View,
            TracePermission::Create,
            TracePermission::Install,
            TracePermission::Stop,
            TracePermission::Remove,
        ]
    }

    fn impact() -> TargetImpact {
        TargetImpact {
            severity: ImpactSeverity::High,
            may_pause_target: Some(true),
            affected_threads: None,
            estimated_bytes: Some(4_096),
            estimated_duration_ms: Some(1_000),
            authorized_risk_tier: Some("R3".to_string()),
            notes: Some("retransform 会触发一次安全点".to_string()),
        }
    }

    fn failure() -> AuditErrorInfo {
        AuditErrorInfo::new(
            "E-PROBE-INSTALL",
            "PROBE",
            "装载器拒绝了这个类",
            "INSTALL",
            true,
            "agent-jvmti",
        )
    }

    /// 一条指定动作与结果的基准记录（齐备字段由调用方按需挖空）。
    fn record(operation: ProbeOperation, outcome: AuditOutcome, now: i64) -> ProbeAudit {
        let mut audit = ProbeAudit::open(operation, &probe(), "alice", &granted(), now);
        audit.outcome = outcome;
        audit.authorization = AuthorizationRef {
            token_ref: Some("token-1".to_string()),
            approval_ref: None,
            policy_version: Some("layered-policy-v1".to_string()),
        };
        audit.installed_at_millis = Some(20);
        audit.config.installed_methods = Some(1);
        audit.config.unsupported_methods = Some(0);
        audit.impact = Some(impact());
        audit
    }

    fn request_enabling(item: CaptureItem) -> CaptureRequest {
        let mut request = CaptureRequest::default();
        match item {
            CaptureItem::MethodArguments => request.method_arguments = true,
            CaptureItem::ReturnValues => request.return_values = true,
            CaptureItem::FullObjectContent => request.full_object_content = true,
            CaptureItem::RequestBody => request.request_body = true,
            CaptureItem::AuthTokens => request.auth_tokens = true,
            CaptureItem::Passwords => request.passwords = true,
            CaptureItem::SensitiveExceptionMessages => request.sensitive_exception_messages = true,
            CaptureItem::PersonalData => request.personal_data = true,
            CaptureItem::Unspecified => {}
        }
        request
    }

    #[test]
    fn the_ten_audit_fields_are_named_verbatim() {
        assert_eq!(PROBE_AUDIT_FIELDS.len(), 10);
        assert_eq!(AUDIT_FIELD_COUNT, 10, "§17.5 点名十项");
        let mut seen: Vec<&str> = Vec::new();
        for field in PROBE_AUDIT_FIELDS {
            assert!(!field.is_empty());
            assert!(
                !seen.contains(&field),
                "重复标签「{field}」，必填表会因而少一项"
            );
            seen.push(field);
        }
        assert!(!PROBE_AUDIT_FIELDS.contains(&"UNSPECIFIED"));
        // 第十一条必须与十项分开计，否则「§17.5 齐了」这个断言失去对账价值。
        assert!(!PROBE_AUDIT_FIELDS.contains(&IMPACT_FIELD_TAG));
    }

    #[test]
    fn the_default_scope_and_the_prohibited_list_do_not_overlap() {
        assert_eq!(DEFAULT_COLLECTION_SCOPE.len(), 6, "§17.1 默认采六类");
        for allowed in DEFAULT_COLLECTION_SCOPE {
            assert!(
                !PROHIBITED_CAPTURE_ITEMS.contains(&allowed),
                "「{allowed}」同时出现在默认采集面与禁采清单里，两份白名单必有一处错"
            );
        }
    }

    #[test]
    fn the_eight_prohibited_items_are_named_verbatim() {
        let tags: Vec<&str> = CaptureItem::ALL
            .iter()
            .copied()
            .filter(|item| *item != CaptureItem::Unspecified)
            .map(CaptureItem::label)
            .collect();
        assert_eq!(tags, PROHIBITED_CAPTURE_ITEMS.to_vec());
        for item in CaptureItem::ALL {
            assert_eq!(CaptureItem::parse(item.label()), item, "{}", item.label());
        }
        assert_eq!(
            CaptureItem::parse("METHOD_LOCALS"),
            CaptureItem::Unspecified,
            "未知采集面不得落「可授权的第一项」"
        );
    }

    #[test]
    fn a_default_capture_request_needs_no_sensitive_permission() {
        // §17.1 默认采集与 §17.2 默认禁采是同一条规约的两面。
        let request = CaptureRequest::default();
        assert!(request.is_default_scope());
        assert!(request.requested().is_empty());
        let grant = authorize_capture(&request, &granted()).expect("默认范围无需额外权限");
        assert!(grant.is_default_only());
    }

    #[test]
    fn authorizable_items_need_the_independent_sensitive_permission() {
        for item in CaptureItem::ALL {
            if item.tier() != CaptureTier::Authorizable {
                continue;
            }
            let request = request_enabling(item);
            let refused = authorize_capture(&request, &granted())
                .expect_err("{item:?} 不得在没有敏感权限时放行");
            assert_eq!(
                refused,
                vec![CaptureRefusal::NeedsSensitive { item }],
                "{} 的拒绝理由应当指向 §17.3 的独立权限",
                item.label()
            );
            let mut with_sensitive = granted();
            with_sensitive.push(TracePermission::Sensitive);
            let grant =
                authorize_capture(&request, &with_sensitive).expect("显式授予敏感权限后应放行");
            assert_eq!(grant.items, vec![item]);
            assert!(!grant.is_default_only());
        }
    }

    #[test]
    fn credentials_and_personal_data_never_become_collectable() {
        let mut with_sensitive = granted();
        with_sensitive.push(TracePermission::Sensitive);
        let mut never = 0;
        for item in CaptureItem::ALL {
            if item == CaptureItem::Unspecified {
                // 兜底档也算禁止：未知采集面按最严处置。
                assert_eq!(item.tier(), CaptureTier::Prohibited);
                continue;
            }
            if item.tier() != CaptureTier::Prohibited {
                continue;
            }
            never += 1;
            let refusals = match authorize_capture(&request_enabling(item), &with_sensitive) {
                Err(refusals) => refusals,
                Ok(grant) => panic!("{} 拿到敏感权限也不得放行：{grant:?}", item.label()),
            };
            assert_eq!(refusals, vec![CaptureRefusal::Never { item }]);
        }
        assert_eq!(never, 4, "§17.2 后四项为无条件禁止档");
    }

    #[test]
    fn every_refusal_is_reported_in_one_answer() {
        let request = CaptureRequest {
            method_arguments: true,
            passwords: true,
            personal_data: true,
            ..CaptureRequest::default()
        };
        let refusals = authorize_capture(&request, &granted()).expect_err("三项均应被拒");
        assert_eq!(refusals.len(), 3, "逐条试探会把一次拒绝拆成多次");
        assert_eq!(refusals[0].reason(), "缺 METHOD_TRACE_SENSITIVE 独立授权");
        assert_eq!(refusals[1].reason(), "§17.2 无条件禁止采集");
        assert_eq!(refusals[2].item(), CaptureItem::PersonalData);
    }

    #[test]
    fn an_open_record_fills_the_first_four_items_from_the_probe() {
        let audit = ProbeAudit::open(ProbeOperation::Declare, &probe(), "alice", &granted(), 42);
        assert_eq!(audit.operator, "alice");
        assert!(audit.target.contains("pid=1234"), "{}", audit.target);
        assert_eq!(
            audit.target_method,
            "com/example/OrderService#createOrder(Lcom/example/Order;)V"
        );
        assert_eq!(audit.config.sampling, "RATE_LIMITED:500");
        assert_eq!(audit.config.rate_ceiling, Some(500));
        assert!(audit.config.bounded);
        assert_eq!(
            audit.config.event_kinds,
            vec!["ENTRY".to_string(), "EXIT".to_string()]
        );
        assert!(
            !audit.config.sensitive_granted,
            "§17.3：敏感权限不会顺手出现"
        );
        assert_eq!(audit.outcome, AuditOutcome::Unknown);
        assert!(audit.captured.is_empty());
        assert_eq!(audit.recorded_at_millis, 42);
    }

    #[test]
    fn a_declare_record_needs_no_install_or_removal_time() {
        let audit = ProbeAudit::open(ProbeOperation::Declare, &probe(), "alice", &granted(), 42);
        assert!(audit.is_complete(), "{:?}", audit.missing_fields());
        assert!(
            !audit.carries_all_ten_fields(),
            "Declare 本来就没有安装/撤销时间，两者不得被混为一谈"
        );
    }

    #[test]
    fn a_successful_install_without_a_timestamp_is_refused_by_the_ledger() {
        let mut audit = record(ProbeOperation::Install, AuditOutcome::Allowed, 30);
        audit.installed_at_millis = None;
        let missing = audit.missing_fields();
        assert_eq!(missing, vec!["INSTALL_TIME"]);
        let mut ledger = ProbeAuditLedger::local();
        let error = ledger
            .record(audit.clone())
            .expect_err("缺安装时间的记录不得入账");
        assert!(error.is_incomplete());
        assert_eq!(ledger.records().len(), 0);
        assert_eq!(ledger.quarantined().len(), 1, "拒收不等于丢弃");
        assert_eq!(ledger.quarantined()[0].audit, audit);
        assert!(!ledger.is_clean());
    }

    #[test]
    fn the_impact_record_is_required_whenever_the_target_is_touched() {
        let mut audit = record(ProbeOperation::Install, AuditOutcome::Allowed, 30);
        audit.impact = None;
        assert_eq!(audit.missing_fields(), vec![IMPACT_FIELD_TAG]);
        // Declare 不触及目标，因此不要求影响记录。
        let declared = ProbeAudit::open(ProbeOperation::Declare, &probe(), "alice", &granted(), 1);
        assert!(declared.impact.is_none());
        assert!(declared.is_complete());
    }

    #[test]
    fn an_unevaluated_impact_does_not_count_as_a_record() {
        // `Some(未评估)` 与 `None` 在影响这件事上是同一个空：不能让一个空壳过关。
        let mut audit = record(ProbeOperation::Install, AuditOutcome::Allowed, 30);
        audit.impact = Some(TargetImpact::unevaluated());
        assert_eq!(audit.missing_fields(), vec![IMPACT_FIELD_TAG]);
    }

    #[test]
    fn a_refused_operation_may_have_no_authorization_but_must_say_why() {
        let mut audit = record(ProbeOperation::Install, AuditOutcome::Denied, 30);
        audit.authorization = AuthorizationRef::pending();
        assert!(
            audit.is_field_present("AUTHORIZATION"),
            "「被拒所以没授权」是完整答案，要求非空只会迫使编一个 ID"
        );
        assert_eq!(audit.missing_fields(), vec!["FAILURE_REASON"]);
        audit.failure = Some(failure());
        assert!(audit.is_complete(), "{:?}", audit.missing_fields());
    }

    #[test]
    fn a_stop_must_settle_overhead_and_drop_count() {
        let mut audit = record(ProbeOperation::Stop, AuditOutcome::Allowed, 40);
        assert_eq!(
            audit.missing_fields(),
            vec!["COLLECTION_OVERHEAD", "DROPPED_EVENT_COUNT"],
            "Stop 是结账点：这两项此时不可能不可知"
        );
        audit.overhead = Some(CollectionOverhead {
            added_micros_per_invocation: Some(12),
            peak_buffer_bytes: Some(8_192),
            events_per_second: Some(480),
            retransform_count: Some(1),
        });
        audit.dropped_events = Some(0);
        assert!(audit.is_complete(), "{:?}", audit.missing_fields());
        // 齐备不等于「十项都有」：Stop 本来就没有撤销时间。
        assert!(!audit.carries_all_ten_fields());
    }

    #[test]
    fn a_finished_removal_can_carry_all_ten_items() {
        let mut audit = record(ProbeOperation::Remove, AuditOutcome::Allowed, 60);
        audit.overhead = Some(CollectionOverhead {
            added_micros_per_invocation: Some(1),
            peak_buffer_bytes: Some(2),
            events_per_second: Some(3),
            retransform_count: Some(4),
        });
        audit.dropped_events = Some(0);
        audit.removed_at_millis = Some(70);
        assert!(
            !audit.carries_all_ten_fields(),
            "成功操作本来就没有失败原因，缺项不能算失职"
        );
        audit.failure = Some(failure());
        assert!(audit.carries_all_ten_fields());
        assert!(audit.is_complete());
    }

    #[test]
    fn an_unmeasured_overhead_is_not_a_zero_overhead() {
        let overhead = CollectionOverhead::unmeasured();
        assert!(!overhead.is_measured());
        assert!(
            !overhead.is_zero_where_measured(),
            "一个都没测不能读成「测得开销为零」"
        );
        assert_eq!(overhead.missing_dimensions().len(), 4);
        assert_eq!(overhead.describe().matches("UNMEASURED").count(), 4);
        // 全 None 的开销结构也不能让 §17.5 第 8 项过关。
        let mut audit = record(ProbeOperation::Stop, AuditOutcome::Allowed, 40);
        audit.overhead = Some(overhead);
        audit.dropped_events = Some(0);
        assert_eq!(audit.missing_fields(), vec!["COLLECTION_OVERHEAD"]);
    }

    #[test]
    fn a_measured_zero_is_a_fact_not_a_missing_item() {
        let overhead = CollectionOverhead {
            added_micros_per_invocation: Some(0),
            peak_buffer_bytes: Some(0),
            events_per_second: Some(0),
            retransform_count: Some(0),
        };
        assert!(overhead.is_measured());
        assert!(overhead.is_zero_where_measured());
        assert!(overhead.missing_dimensions().is_empty());
        assert!(!overhead.describe().contains("UNMEASURED"));
    }

    #[test]
    fn partial_measurement_names_the_missing_dimensions() {
        let overhead = CollectionOverhead {
            added_micros_per_invocation: Some(30),
            ..CollectionOverhead::unmeasured()
        };
        assert_eq!(
            overhead.missing_dimensions(),
            vec![
                "PEAK_BUFFER_BYTES",
                "EVENTS_PER_SECOND",
                "RETRANSFORM_COUNT"
            ]
        );
        assert!(
            !overhead.is_zero_where_measured(),
            "测到的那一项是 30，不是零"
        );
    }

    #[test]
    fn an_incoherent_install_receipt_is_not_copied_into_the_record() {
        let incoherent = ProbeInstallResult {
            probe_id: probe().id.to_string(),
            installed_count: 3,
            unsupported_count: 0,
            installed_methods: vec![method()],
            grade: SupportGrade::Supported,
            notes: None,
        };
        let mut audit =
            ProbeAudit::open(ProbeOperation::Install, &probe(), "alice", &granted(), 30);
        assert!(!audit.apply_install(&incoherent, 30));
        assert!(audit.installed_at_millis.is_none());
        assert_eq!(audit.config.installed_methods, None);
        assert!(
            audit
                .note
                .as_deref()
                .is_some_and(|text| text.contains("REFUSED_WELL_FORMEDNESS")),
            "被拒的原因本身也要可见"
        );
    }

    #[test]
    fn a_well_formed_receipt_sets_the_install_time() {
        let receipt = ProbeInstallResult {
            probe_id: probe().id.to_string(),
            installed_count: 1,
            unsupported_count: 2,
            installed_methods: vec![method()],
            grade: SupportGrade::PartiallySupported,
            notes: None,
        };
        let mut audit =
            ProbeAudit::open(ProbeOperation::Install, &probe(), "alice", &granted(), 30);
        audit.outcome = AuditOutcome::Allowed;
        assert!(audit.apply_install(&receipt, 31));
        assert_eq!(audit.installed_at_millis, Some(31));
        assert_eq!(audit.config.installed_methods, Some(1));
        assert_eq!(audit.config.unsupported_methods, Some(2));
        assert_eq!(
            audit.config.grade, "PARTIALLY_SUPPORTED",
            "支持度以回执为准"
        );
    }

    #[test]
    fn residual_events_are_disclosed_separately_from_drops() {
        let mut audit = record(ProbeOperation::Remove, AuditOutcome::Allowed, 60);
        audit.overhead = Some(CollectionOverhead {
            added_micros_per_invocation: Some(5),
            peak_buffer_bytes: Some(1_024),
            events_per_second: Some(10),
            retransform_count: Some(0),
        });
        audit.dropped_events = Some(3);
        let removal = ProbeRemovalResult {
            probe_id: audit.probe_id.to_string(),
            removed: true,
            residual_events: 7,
            state_after: ProbeState::Removed,
            notes: None,
        };
        audit.apply_removal(&removal, 70);
        assert_eq!(audit.removed_at_millis, Some(70));
        assert_eq!(audit.dropped_events, Some(3), "残留不得并入丢弃量");
        let note = audit.note.clone().expect("残留必须可见");
        assert!(note.contains("residual_events=7"), "{note}");
        assert!(audit.is_complete(), "{:?}", audit.missing_fields());
    }

    #[test]
    fn an_idempotent_removal_records_no_second_removal_time() {
        let mut audit = record(ProbeOperation::Remove, AuditOutcome::Allowed, 60);
        audit.overhead = Some(CollectionOverhead {
            added_micros_per_invocation: Some(0),
            peak_buffer_bytes: Some(0),
            events_per_second: Some(0),
            retransform_count: Some(0),
        });
        audit.dropped_events = Some(0);
        let no_op = ProbeRemovalResult {
            probe_id: audit.probe_id.to_string(),
            removed: false,
            residual_events: 0,
            state_after: ProbeState::Removed,
            notes: None,
        };
        audit.removed_at_millis = None;
        audit.apply_removal(&no_op, 80);
        assert!(
            audit.removed_at_millis.is_none(),
            "本次什么都没做，不得写一个看上去合法的时间"
        );
        assert_eq!(audit.missing_fields(), vec!["REMOVAL_TIME"]);
    }

    #[test]
    fn the_ledger_tracks_which_operations_have_been_recorded() {
        let mut ledger = ProbeAuditLedger::local();
        let probe = probe();
        for (operation, outcome) in [
            (ProbeOperation::Declare, AuditOutcome::Allowed),
            (ProbeOperation::Install, AuditOutcome::Allowed),
        ] {
            let mut audit = record(operation, outcome, 30);
            if operation == ProbeOperation::Declare {
                audit = ProbeAudit::open(operation, &probe, "alice", &granted(), 30);
            }
            ledger
                .record(audit)
                .unwrap_or_else(|error| panic!("{operation:?} 应当可入账：{error:?}"));
        }
        let covered = ledger.operations_of(&probe.id);
        assert_eq!(
            covered,
            vec![ProbeOperation::Declare, ProbeOperation::Install]
        );
        let missing = ledger.operations_without_record(
            &probe.id,
            &[
                ProbeOperation::Declare,
                ProbeOperation::Install,
                ProbeOperation::Stop,
                ProbeOperation::Remove,
            ],
        );
        assert_eq!(missing, vec![ProbeOperation::Stop, ProbeOperation::Remove]);
        assert!(ledger.is_clean());
    }

    #[test]
    fn a_recorded_impact_gap_is_visible_as_a_gap() {
        // Declare 不要求影响，Install 要求：台账必须能只报出后者。
        let mut audit = record(ProbeOperation::Install, AuditOutcome::Allowed, 30);
        audit.impact = Some(TargetImpact::unevaluated());
        audit.authorization = AuthorizationRef {
            token_ref: Some("token-1".to_string()),
            approval_ref: None,
            policy_version: None,
        };
        let mut ledger = ProbeAuditLedger::local();
        // 先让不完整检查放行：填上影响以外的必填项。
        assert_eq!(audit.missing_fields(), vec![IMPACT_FIELD_TAG]);
        audit.impact = Some(impact());
        ledger.record(audit).expect("齐备即可入账");
        assert!(
            ledger.operations_missing_impact().is_empty(),
            "影响记录已存时不得误报"
        );
    }

    #[test]
    fn the_chained_ledger_keeps_both_the_chain_and_the_mirror() {
        let sink = Arc::new(MemoryAuditSink::new());
        let log = Arc::new(SecuredAuditLog::new(sink.clone()));
        let mut ledger = ProbeAuditLedger::chained(log);
        let mut audit = record(ProbeOperation::Stop, AuditOutcome::Allowed, 40);
        audit.overhead = Some(CollectionOverhead {
            added_micros_per_invocation: Some(1),
            peak_buffer_bytes: Some(2),
            events_per_second: Some(3),
            retransform_count: Some(4),
        });
        audit.dropped_events = Some(0);
        let reference = ledger.record(audit.clone()).expect("完整记录应能落链");
        assert_eq!(
            reference.event_ref.as_deref(),
            Some(audit.event_id.to_string().as_str()),
            "AuditRef 必须回指链上那一条"
        );
        assert!(
            reference.decision_ref.is_none(),
            "决策链条目由 policy::security 侧回指"
        );
        assert_eq!(ledger.records().len(), 1, "落链后内存倒影仍在");
        let events = sink.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_id, audit.event_id);
        assert_eq!(events[0].action, AuditAction::OnlineDiagnostic);
    }

    #[test]
    fn re_rendering_the_record_does_not_create_a_second_identity() {
        let audit = record(ProbeOperation::Declare, AuditOutcome::Allowed, 40);
        let first = audit.to_audit_event();
        let second = audit.to_audit_event();
        assert_eq!(first.event_id, second.event_id, "重渲染不得造第二个身份");
        assert_eq!(first.event_id, audit.event_id);
        assert_eq!(first.detail, second.detail);
    }

    #[test]
    fn probe_operations_map_onto_the_existing_audit_vocabulary() {
        assert_eq!(
            audit_action_of(ProbeOperation::Declare),
            AuditAction::ConfigChange
        );
        for operation in [
            ProbeOperation::Install,
            ProbeOperation::Activate,
            ProbeOperation::Stop,
            ProbeOperation::Remove,
            ProbeOperation::Unspecified,
        ] {
            let action = audit_action_of(operation);
            assert_eq!(
                action,
                AuditAction::OnlineDiagnostic,
                "{}",
                operation.label()
            );
            assert!(
                action.touches_target(),
                "触及目标的判定复用 audit 侧，不在本层另立一套"
            );
            assert!(critical_gate(operation).is_some());
        }
        assert!(
            critical_gate(ProbeOperation::Declare).is_none(),
            "没碰目标的操作不该过关键操作闸门"
        );
        assert!(!audit_action_of(ProbeOperation::Declare).touches_target());
    }

    #[test]
    fn refusal_and_failure_get_different_exit_codes() {
        assert_eq!(exit_code_of(AuditOutcome::Allowed), ExitCode::Success);
        assert_eq!(
            exit_code_of(AuditOutcome::Denied),
            ExitCode::PolicyDenied,
            "「不该做」与「没做成」共用一个码，门禁面就分不开"
        );
        assert_eq!(exit_code_of(AuditOutcome::Failed), ExitCode::GeneralFailure);
        assert_eq!(exit_code_of(AuditOutcome::Cancelled), ExitCode::Cancelled);
        assert_eq!(exit_code_of(AuditOutcome::Timeout), ExitCode::Timeout);
        assert_eq!(
            exit_code_of(AuditOutcome::Unknown),
            ExitCode::UnknownState,
            "结果不可确认不是一次确定失败"
        );
        assert_eq!(
            exit_code_of(AuditOutcome::PartiallyAllowed),
            ExitCode::PartialSuccess
        );
    }

    #[test]
    fn no_prohibited_payload_field_exists_anywhere_in_the_shape() {
        // §17.2 的第一道闸：结构里根本没有可装负载的位置。
        let audit = record(ProbeOperation::Remove, AuditOutcome::Allowed, 60);
        let text = serde_json::to_string(&audit).expect("序列化");
        for forbidden in [
            "\"method_arguments\"",
            "\"args\"",
            "\"arguments\"",
            "\"return_values\"",
            "\"return_value\"",
            "\"full_object_content\"",
            "\"request_body\"",
            "\"auth_tokens\"",
            "\"passwords\"",
            "\"personal_data\"",
        ] {
            assert!(
                !text.contains(forbidden),
                "审计形状出现了 §17.2 禁止项 {forbidden}：{text}"
            );
        }
    }

    #[test]
    fn a_secret_smuggled_into_free_text_is_masked_at_the_boundary() {
        // §17.2 的第二道闸：能写的只有脱敏后的文本。
        let audit = record(ProbeOperation::Install, AuditOutcome::Allowed, 30)
            .with_note("token=supersecretvalue path=/Users/alice/app.jar");
        let note = audit.note.clone().expect("note 已写入");
        assert!(!note.contains("supersecretvalue"), "{note}");
        assert!(note.contains("<user>"), "主目录必须被屏蔽：{note}");
        let event = audit.to_audit_event();
        let detail = event.detail.clone().expect("detail 已写");
        assert!(!detail.contains("supersecretvalue"), "{detail}");
    }

    #[test]
    fn sensitive_values_in_the_config_are_masked_on_write() {
        let config = ProbeConfigRecord {
            sampling: "password=hunter2".to_string(),
            ..ProbeConfigRecord::default()
        };
        let parameters = config.to_parameters();
        let text = serde_json::to_string(&parameters).expect("序列化");
        assert!(
            !text.contains("hunter2"),
            "配置快照里的凭据必须被脱敏：{text}"
        );
        assert_eq!(
            parameters.len(),
            8,
            "探针配置的八个维度全部要落审计，少一个就回答不了「当时采的是什么」"
        );
    }

    #[test]
    fn authorization_reference_labels_are_exhaustive() {
        assert_eq!(authorization_label(&AuthorizationRef::pending()), "NONE");
        let token = AuthorizationRef {
            token_ref: Some("t".to_string()),
            approval_ref: None,
            policy_version: None,
        };
        assert_eq!(authorization_label(&token), "TOKEN");
        let approval = AuthorizationRef {
            token_ref: None,
            approval_ref: Some("a".to_string()),
            policy_version: None,
        };
        assert_eq!(authorization_label(&approval), "APPROVAL");
        let both = AuthorizationRef {
            token_ref: Some("t".to_string()),
            approval_ref: Some("a".to_string()),
            policy_version: None,
        };
        assert_eq!(authorization_label(&both), "TOKEN+APPROVAL");
    }

    #[test]
    fn the_probe_audit_survives_a_serde_round_trip() {
        for operation in ProbeOperation::ALL {
            let audit = record(operation, AuditOutcome::Allowed, 30);
            let text = serde_json::to_string(&audit).expect("序列化");
            let back: ProbeAudit = serde_json::from_str(&text).expect("反");
            assert_eq!(back, audit, "{}", operation.label());
        }
        for item in CaptureItem::ALL {
            let text = serde_json::to_string(&item).expect("序列化");
            assert_eq!(
                serde_json::from_str::<CaptureItem>(&text).expect("反"),
                item,
                "{text}"
            );
        }
        let unknown: CaptureItem =
            serde_json::from_str("\"METHOD_LOCALS\"").expect("未知标签不得报错");
        assert_eq!(unknown, CaptureItem::Unspecified);
        let request = CaptureRequest {
            method_arguments: true,
            personal_data: true,
            ..CaptureRequest::default()
        };
        let text = serde_json::to_string(&request).expect("序列化");
        assert_eq!(
            serde_json::from_str::<CaptureRequest>(&text).expect("反"),
            request
        );
    }

    #[test]
    fn the_config_snapshot_keeps_sampling_out_of_debug_format() {
        let strategies = [
            SamplingStrategy::All,
            SamplingStrategy::RateLimited {
                max_events_per_sec: 25,
            },
            SamplingStrategy::CountSampled { every_n: 8 },
            SamplingStrategy::Unspecified,
        ];
        let described: Vec<String> = strategies.into_iter().map(describe_sampling).collect();
        assert_eq!(
            described,
            vec![
                "ALL".to_string(),
                "RATE_LIMITED:25".to_string(),
                "COUNT_SAMPLED:8".to_string(),
                "UNSPECIFIED".to_string(),
            ]
        );
        for text in &described {
            assert!(
                !text.contains("SamplingStrategy"),
                "Debug 格式不是落盘契约：{text}"
            );
        }
    }
}
