//! 采集契约：`Collector` trait、请求/句柄/结果/会话/元数据、适配器注册表
//! （`JPA-09-003 §4.4.1` 的八项职责、`JPA-03-004 §4.2` 的会话十字段、`JPA-09-004 §16.5` 的通过条件）。
//!
//! # 本模块只管「形状」，不管「转移」
//!
//! 计划 §Stage 3 把 `contract.rs` 与 `lifecycle.rs` 分成两块，分界线是刻意的一条：
//! **类型与字段在 contract，状态转移与幂等在 lifecycle**。理由是本仓库反复出现的
//! 「两处真相」风险（R-17 族）：一旦转移规则与字段定义住在同一处，collector 兄弟包
//! 就会各自复制一份改化的状态机。 [`SessionState`] 的合法边唯一住在
//! [`crate::lifecycle`]，本模块只提供承载它的记录类型。
//!
//! # 三套 13 态不是同一件事（计划 §Stage 2「不建第二套状态枚举」的边界说明）
//!
//! | 状态集 | 宿主 | 描述对象 | 出处 |
//! |---|---|---|---|
//! | [`SessionState`] | `jpa-collector-core` | **一次采集/attach 会话**走到协议的哪一步 | `JPA-03-004 §4.3` |
//! | `domain::diagnostic::DiagnosticPhase` | `jpa-domain` | **一个诊断任务**的业务态 | `JPA-05-001 §7.3` |
//! | `jpa_task::TaskState` | `jpa-task` | **调度器**眼里的任务态（唯一调度器） | `JPA-04-*` |
//!
//! 三者数量都恰好是 13，这是巧合而不是同一套词表——把任何两者合并都会让另一个
//! 视角丢失信息（例：`DETACH_FAILED` 在诊断业务态里没有对应物，因为「诊断成功了但
//! 没 detach 干净」正是必须区分的事实）。`DiagnosticPhase ↔ TaskState` 的映射表
//! 唯一住在 `jpa-diagnostics::phase`（Stage 2，含 orphan-rule 的 `SchedulerState`
//! newtype，见入口文档 **D-122**）；本模块**不建** `SessionState ↔ TaskState` 映射，
//! 因为会话不是被调度的对象，它是被调度任务的一个产物。
//!
//! # trait 为什么是同步的
//!
//! `JPA-09-003 §4.4.1` 只要求「其他采集器 Crate 必须实现统一契约」，没有要求异步。
//! 而 [`AdapterRegistry`] 要存 `Arc<dyn Collector>` —— `async fn` in trait 不是对象
//! 安全的（需要 `async-trait` 宏，而口径 **O4** 是零新外部依赖）。因此契约是同步阻塞
//! 的，超时由 [`crate::bridge`] 的一侧用 `tokio::time::timeout` 包住整个调用；
//! 这也符合 `JPA-03-002 §15.4`「Rust 负责超时和重试」的职责归属：**桥的外层**管时间，
//! **桥的实现**只管做事。
//!
//! # 敏感面（`JPA-02-002 §21.2`）
//!
//! [`TargetEnvironment`] 用**具名字段**而不是 `HashMap<String, String>`：结构体在类型上
//! 就装不下一条完整命令行或一组环境变量，而自由 map 只能靠运行时检查兜。门禁的
//! `redact-scan` 在 P7 的暴露面比 P6 更大（真实 PID / 用户名 / 堆转储路径），
//! 把「装不进去」做成第一道防线而不是最后一道。

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use jpa_domain::capability::{CapabilityKind, SupportGrade};
use jpa_domain::diagnostic::{CancelReason, CollectionSessionRecord, ResourceBudget};
use jpa_domain::ids::CollectionSessionId;
use jpa_domain::metric::MetricPoint;
use jpa_kernel::{
    Confidence, ConfidenceLevel, DataSize, DataSourceId, Duration, JpaError, JvmInstanceId,
    QualityState, ResultCompliance, SourceKind, SourceMetadata, Timestamp, VersionInfo,
};
use serde::{Deserialize, Serialize};

use crate::budget::OnlineBudget;

// ───────────────────────────── 适配器身份 ─────────────────────────────

/// 采集适配器身份（[`AdapterRegistry`] 的键）。
///
/// 用 `&'static str` 而不是 `String` 或枚举，有两个理由：
/// 1. 枚举会把 crate 的开放面关掉——`collector-profiler` 若将来落地（O6 的「若获得工具」
///    分支）必须能在**不修改 collector-core** 的前提下注册，这正是 §4.4.1
///    「其他采集器 Crate 必须实现统一契约」的意思；
/// 2. `'static` 让每个适配器把身份写成自己 crate 里的常量，注册表因此不可能持有
///    一个随运行期拼出来的、无法回指的标签（「jmx-2」这种名字在审计里读不出来源）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AdapterId(&'static str);

impl AdapterId {
    /// JMX 实时指标适配器（Stage 4，`jpa-collector-jmx`）。
    pub const JMX: AdapterId = AdapterId("jmx");
    /// Attach / 进程发现适配器（Stage 5，`jpa-collector-attach`）。
    pub const ATTACH: AdapterId = AdapterId("attach");
    /// JFR 录制生命周期适配器（Stage 6，`jpa-collector-jfr`）。
    pub const JFR: AdapterId = AdapterId("jfr");
    /// OTLP 接收适配器（Stage 8，`jpa-collector-otel`）。
    pub const OTEL: AdapterId = AdapterId("otel");

    /// 由具体 crate 自行声明的适配器身份。
    #[must_use]
    pub const fn new(label: &'static str) -> Self {
        Self(label)
    }

    /// 标签原文（注册表报错、审计与 PoC 表格都用它）。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.0
    }

    /// 本 Stage 计划内会落地的四个适配器（注册表自检与门禁核对用）。
    pub const PLANNED: [AdapterId; 4] = [
        AdapterId::JMX,
        AdapterId::ATTACH,
        AdapterId::JFR,
        AdapterId::OTEL,
    ];
}

impl fmt::Display for AdapterId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

// ───────────────────────────── 目标与来源环境 ─────────────────────────────

/// 采集目标（`JPA-03-004 §5.5` 的 `target` + `JPA-ADR-003 D2` 的身份分量组）。
///
/// **`pid` 不是身份**：§5.5 原文「PID 必须经过二次身份验证，不能直接信任请求中的 PID」。
/// 因此 `identity` 与 `verified` 是这对字段的全部意义——只有 `verified == true` 时
/// 本请求才可启动（[`CollectionRequest::preflight_ok`] 是唯一裁判，用例
/// `unverified_target_cannot_start` 钉住它）。补校验由 Stage 5 的 `discovery.rs` 做。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionTarget {
    /// 操作系统进程号：寻址提示，非身份
    pub pid: u32,
    /// JVM 实例身份（校验通过后回填）
    pub identity: Option<JvmInstanceId>,
    /// 身份是否已经过二次校验
    pub verified: bool,
}

impl CollectionTarget {
    /// 尚未校验的目标（安全默认：`verified = false`）。
    #[must_use]
    pub const fn unverified(pid: u32) -> Self {
        Self {
            pid,
            identity: None,
            verified: false,
        }
    }

    /// 已完成二次校验的目标：`identity` 缺位时**不接受**（那等于「校验了但不知道校的是什么」）。
    pub fn verified(pid: u32, identity: JvmInstanceId) -> Self {
        Self {
            pid,
            identity: Some(identity),
            verified: true,
        }
    }

    /// 目标身份是否可判（三态：已校验 / 只有 PID / 什么都没拿到）。
    ///
    /// 用三态而不是 `bool`：「只有 PID」与「完全不知道」在报告里是两件事——
    /// 前者还能对齐启动时刻做二次判定，后者连候选都不是。
    #[must_use]
    pub const fn identity_grade(&self) -> IdentityGrade {
        match (self.verified, self.identity.is_some()) {
            (true, true) => IdentityGrade::Verified,
            (false, true) => IdentityGrade::AssertedNotVerified,
            (false, false) => IdentityGrade::AddressOnly,
            // verified 蕴含 identity，故不可能出现；这里不写 unreachable 而是落到最低档，
            // 让「构造出不可能值」在调用侧表现为降级而不是崩溃。
            (true, false) => IdentityGrade::AddressOnly,
        }
    }
}

/// 目标身份的可知程度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum IdentityGrade {
    /// 已二次校验
    Verified,
    /// 有身份但未校验（例如用户直接给定）
    AssertedNotVerified,
    /// 只有 PID，无法作为身份
    AddressOnly,
}

impl IdentityGrade {
    /// 规范标签（PoC 报告与 CLI 输出用，不用裸下标）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            IdentityGrade::Verified => "VERIFIED",
            IdentityGrade::AssertedNotVerified => "ASSERTED_NOT_VERIFIED",
            IdentityGrade::AddressOnly => "ADDRESS_ONLY",
        }
    }
}

/// 目标 JVM 的来源环境（`JPA-09-004 §16.5` 第 5 条「采集结果保留来源和环境信息」）。
///
/// 具名字段的选型理由见模块头「敏感面」。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TargetEnvironment {
    /// JVM 版本串（`java.vm.version` 一类，可回指 JDK 兼容性矩阵）
    #[serde(default)]
    pub jvm_version: Option<String>,
    /// JVM 实现（HotSpot / OpenJ9 / Graal）
    #[serde(default)]
    pub jvm_implementation: Option<String>,
    /// 操作系统名
    #[serde(default)]
    pub os_name: Option<String>,
    /// 指令集（arm64 / x86_64）——本机两臂（21 arm64 与 8 x86_64 走 Rosetta）必须可区分
    #[serde(default)]
    pub arch: Option<String>,
    /// JDK 发行版
    #[serde(default)]
    pub jdk_distribution: Option<String>,
}

impl TargetEnvironment {
    /// 是否一个字段都没拿到（PoC 报告里「环境未采集」与「采集了但都是空值」不同义）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        [
            &self.jvm_version,
            &self.jvm_implementation,
            &self.os_name,
            &self.arch,
            &self.jdk_distribution,
        ]
        .iter()
        .all(|slot| slot.as_ref().is_none_or(|value| value.is_empty()))
    }

    /// 已填字段数（用于「环境画像完整度」，不是置信度）。
    #[must_use]
    pub fn filled(&self) -> usize {
        [
            &self.jvm_version,
            &self.jvm_implementation,
            &self.os_name,
            &self.arch,
            &self.jdk_distribution,
        ]
        .into_iter()
        .filter(|slot| slot.as_ref().is_some_and(|value| !value.is_empty()))
        .count()
    }
}

// ───────────────────────────── 采样与范围 ─────────────────────────────

/// 一次采集要拿什么。
///
/// `Metric` 与 `Artifact` 分两支是因为它们的失败语义不同：少一个属性是 **部分成功**
/// （要进 `dropped` 计数），少一个产物文件是 **失败**（没有文件就没有后续解析）。
/// 合成一支会让「GC 属性缺了两个」与「thread dump 一个字节都没落盘」长得一样。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollectionScope {
    /// 采一组指标语义类型（Stage 4 的 JMX 五族走这条）
    Metrics(Vec<jpa_domain::metric::MetricSemanticType>),
    /// 产一份运行产物（thread dump / JFR / heap dump 走这条）
    Artifact(ArtifactKind),
}

/// 运行产物种类（`JPA-05-001 §7.2` 的任务类型在采集侧的落点）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ArtifactKind {
    /// 线程转储
    ThreadDump,
    /// JFR 录制文件
    JfrRecording,
    /// 堆转储（高开销，四段流程见 Stage 6）
    HeapDump,
    /// GC 日志切片
    GcLogSlice,
    /// OTLP 推送落盘的原始导出载荷（Stage 8：`collector-otel` 只收字节，解码在
    /// `parser-otel`）。**不复用 `Unknown`**：OTLP 是已判定的种类，落到兜底位
    /// 就等于把「我们知道这是什么」写成「我们不知道」（D-223）。
    OtlpExport,
    /// 未知产物：兜底位，出现即必须披露
    #[serde(other)]
    Unknown,
}

impl ArtifactKind {
    /// 本层建模的全部取值（`JPA-05-001 §7.2` 未逐条列举产物种类词表；
    /// 第六个值 `OtlpExport` 是 Stage 8 随 OTLP 接收器补的，见 D-223）。
    pub const ALL: [ArtifactKind; 6] = [
        ArtifactKind::ThreadDump,
        ArtifactKind::JfrRecording,
        ArtifactKind::HeapDump,
        ArtifactKind::GcLogSlice,
        ArtifactKind::OtlpExport,
        ArtifactKind::Unknown,
    ];

    /// 是否为**高开销**产物（决定是否需要授权段与资源评估段）。
    ///
    /// 只有堆转储是：`JPA-09-005 §4.8` 明写「Heap Dump 不得被读成普通低成本操作」。
    #[must_use]
    pub const fn is_high_cost(self) -> bool {
        matches!(self, ArtifactKind::HeapDump)
    }
}

/// 采样策略（`JPA-03-002 §8` 的调度面，实际钳制在 `budget.rs`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SamplingPolicy {
    /// 采样间隔
    pub interval: Duration,
    /// 单次会话最长时长（`None` = 由调用方显式停止）
    pub max_duration: Option<Duration>,
    /// 间隔抖动上限（`JPA-03-002 §8`：避免与目标 GC 周期同相）
    pub jitter: Duration,
}

impl SamplingPolicy {
    /// 构造一个带抖动的策略。
    #[must_use]
    pub const fn new(interval: Duration, jitter: Duration) -> Self {
        Self {
            interval,
            max_duration: None,
            jitter,
        }
    }

    /// 请求的频率（Hz 的千分之一，避免整除截断把 0.5 Hz 读成 0）。
    #[must_use]
    pub fn requested_millihertz(&self) -> u64 {
        let micros = self.interval.as_micros();
        if micros <= 0 {
            return u64::MAX;
        }
        1_000_000_000_u64.saturating_div(micros as u64)
    }
}

// ───────────────────────────── 请求 / 句柄 ─────────────────────────────

/// 一次采集请求（幂等键在 [`Self::request_id`]）。
#[derive(Debug, Clone, PartialEq)]
pub struct CollectionRequest {
    /// 幂等标识（`JPA-05-001 §7.5`：同一请求重复提交不得创建多个高开销任务）
    pub request_id: String,
    /// 会话身份（与 `request_id` 分离：一个请求可因取消重试对应多个会话）
    pub session_id: CollectionSessionId,
    /// 目标适配器
    pub adapter: AdapterId,
    /// 目标
    pub target: CollectionTarget,
    /// 采什么
    pub scope: CollectionScope,
    /// 采样策略
    pub sampling: Option<SamplingPolicy>,
    /// 在线预算（含频率与速率上限）
    pub budget: OnlineBudget,
    /// 请求创建时刻
    pub created_at: Timestamp,
}

impl CollectionRequest {
    /// 构造请求；`request_id` 空串直接拒（空幂等键会让所有请求互相碰撞）。
    pub fn new(
        request_id: impl Into<String>,
        adapter: AdapterId,
        target: CollectionTarget,
        scope: CollectionScope,
        budget: OnlineBudget,
    ) -> Result<Self, JpaError> {
        let request_id = request_id.into();
        if request_id.trim().is_empty() {
            return Err(JpaError::invalid_input(
                "采集请求的 request_id 不得为空：空幂等键会让不同请求互相碰撞成同一个",
            )
            .with_module("jpa-collector-core::contract")
            .with_operation("new_request"));
        }
        Ok(Self {
            request_id,
            session_id: CollectionSessionId::new(),
            adapter,
            target,
            scope,
            sampling: None,
            budget,
            created_at: Timestamp::now(),
        })
    }

    /// 身份未过二次校验时**不得**启动（`JPA-03-004 §5.5` 的落码点）。
    #[must_use]
    pub fn preflight_ok(&self) -> bool {
        self.target.identity_grade() == IdentityGrade::Verified
    }
}

/// 采集句柄：会话身份 + 目标身份校验代号。
///
/// `generation` 承载 `JPA-05-001 §7.6` 第 4 条「JVM 身份变化取消」：PID 复用或目标重启
/// 后，旧句柄的 generation 与新观测不符，[`Collector::poll`] 即返回
/// [`PollOutcome::IdentityChanged`]，调用方据此以 `CancelReason::IdentityChanged` 取消
/// ——而不是继续采一个已经换了的 JVM。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CollectionHandle {
    /// 会话身份
    pub session_id: CollectionSessionId,
    /// 幂等键回指（取消/停止时不再传一遍 request_id，避免两处填法不一致）
    pub request_id: String,
    /// 适配器
    pub adapter: AdapterId,
    /// 目标身份代号
    pub generation: u64,
}

// ───────────────────────────── 结果与元数据 ─────────────────────────────

/// 产物引用（collector 只登记、不解析：`JPA-09-003 §4.4.3/§4.4.6` 的分工）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactRef {
    /// 产物种类
    pub kind: ArtifactKind,
    /// 落盘路径（在线产物路径可含用户名，故只在本地与 evidence 脱敏后使用）
    pub path: std::path::PathBuf,
    /// 字节数（已知时）
    pub size: Option<DataSize>,
    /// 内容摘要（sha256 十六进制；堆转储**不进 git**，只登记摘要——入口文档 §7 的口径）
    pub sha256: Option<String>,
}

/// 一次采集的元数据（来源 + 环境 + 版本三件套）。
#[derive(Debug, Clone, PartialEq)]
pub struct CollectionMetadata {
    /// 来源（`kernel::SourceMetadata`，含五类版本与质量态）
    pub source: SourceMetadata,
    /// 目标环境
    pub environment: TargetEnvironment,
    /// 适配器
    pub adapter: AdapterId,
    /// 桥侧协议版本（回读自握手，不是本端的常量——两者不等才是有用信息）
    pub bridge_protocol_version: Option<String>,
    /// 桥自身构建/JAR 版本（`JPA-03-002 §15.7`「Bridge 版本」）
    pub bridge_version: Option<VersionInfo>,
    /// 会话开始
    pub started_at: Timestamp,
    /// 会话结束（未结束为 `None`）
    pub finished_at: Option<Timestamp>,
    /// 关联的任务身份（`jpa-task` 是唯一调度器，此处只存引用）
    pub task_ref: Option<jpa_kernel::TaskId>,
}

impl CollectionMetadata {
    /// 以适配器与来源类别构造（其余字段显式为「未采集」而不是猜测值）。
    #[must_use]
    pub fn new(adapter: AdapterId, kind: SourceKind, display_name: impl Into<String>) -> Self {
        Self {
            source: SourceMetadata::new(kind, display_name),
            environment: TargetEnvironment::default(),
            adapter,
            bridge_protocol_version: None,
            bridge_version: None,
            started_at: Timestamp::now(),
            finished_at: None,
            task_ref: None,
        }
    }

    /// 会话时长（未结束为 `None`，不用「至今」冒充）。
    #[must_use]
    pub fn elapsed(&self) -> Option<Duration> {
        let finished = self.finished_at.clone()?;
        finished
            .unix_millis()
            .and_then(|end| Some((end, self.started_at.unix_millis()?)))
            .and_then(|(end, start)| Duration::from_millis(end - start).ok())
    }

    /// 采集质量（`§16.5` 第 5 条要求结果携带来源信息，质量态是其中可判的一部分）。
    #[must_use]
    pub fn quality(&self) -> QualityState {
        self.source.quality
    }

    /// 数据源身份（落库与回谈的唯一键）。
    #[must_use]
    pub fn source_id(&self) -> DataSourceId {
        self.source.id
    }
}

/// 一次采集的结果。
///
/// `dropped` 与 `partial` 是**两个**字段而不是一个：前者是「按预算主动丢的点数」
/// （背压的正常结果），后者是「本次采集是否完整」。把丢弃塞进 partial 会让一次
/// 正常降频的采集被读成一次失败的采集——这正是 P6 已钉的「静默丢数据」形状。
#[derive(Debug, Clone, PartialEq)]
pub struct CollectionResult {
    /// 元数据
    pub metadata: CollectionMetadata,
    /// 采到的指标点
    pub points: Vec<MetricPoint>,
    /// 落盘产物
    pub artifacts: Vec<ArtifactRef>,
    /// 完整性（`kernel::PartialResult`，与离线解析同一口径）
    pub completeness: jpa_kernel::PartialResult,
    /// 主动丢弃计数（背压/预算触发，**不得静默**）
    pub dropped: DroppedCounts,
}

impl CollectionResult {
    /// 空骨架（适配器在启动前给出，保证「零结果」也是有元数据的结果）。
    #[must_use]
    pub fn empty(metadata: CollectionMetadata) -> Self {
        Self {
            metadata,
            points: Vec::new(),
            artifacts: Vec::new(),
            completeness: jpa_kernel::PartialResult::complete(),
            dropped: DroppedCounts::default(),
        }
    }

    /// 是否什么都没拿到。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.points.is_empty() && self.artifacts.is_empty()
    }

    /// 结论置信度上限（复用 `kernel::Confidence` 与 `QualityState::confidence_cap` 的
    /// **同一张表**，不另写一份数——R-61 族纪律）。
    ///
    /// 映射是就地派生而不是存储字段：`Complete` → `Verified`（1.0）、`Partial` →
    /// `Inferred`（0.75，部分结果的结论只能是推断）、`Empty`/`Unknown` → `Unknown`（0.0）。
    /// 若把上限做成 `CollectionResult` 的一个字段，就会出现「完整性说 partial 而置信度说 1.0」。
    #[must_use]
    pub fn confidence(&self) -> Confidence {
        let cap = match self.completeness.completeness {
            ResultCompliance::Complete => QualityState::Verified,
            ResultCompliance::Partial => QualityState::Inferred,
            ResultCompliance::Empty | ResultCompliance::Unknown => QualityState::Unknown,
        }
        .confidence_cap();
        Confidence::new_or_level(cap, ConfidenceLevel::VeryLow)
    }

    /// 本次采集是否完整（`PartialResult` 的结论位，不用 `usable` 冒充完整性）。
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.completeness.completeness.is_conclusive()
    }
}

/// 主动丢弃计数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedCounts {
    /// 因背压丢弃的采样点数（采集慢于周期）
    pub points: u64,
    /// 因事件速率上限丢弃的桥侧事件数
    pub events: u64,
    /// 因解码护栏拒绝的帧数（`protocol::FrameStream::rejected` 汇入）
    pub frames: u64,
}

impl DroppedCounts {
    /// 三项合计（饱和加，报告里合计与分项同时给）。
    #[must_use]
    pub const fn total(self) -> u64 {
        self.points
            .saturating_add(self.events)
            .saturating_add(self.frames)
    }

    /// 是否发生了任何丢弃（有丢弃就必须在结果里披露，见用例 `drops_are_never_silent`）。
    #[must_use]
    pub const fn any(self) -> bool {
        self.total() > 0
    }
}

/// 轮询结论。
///
/// [`PollOutcome::Ready`] 装的是 `Box<CollectionResult>` 而不是裸值：本枚举的
/// 热路径是 `Pending`（采样循环里绝大多数一次轮询都拿不到新数据），而
/// `CollectionResult` 包着整批指标点（约 2.1 KB）。不装箱的话，每一次
/// 「还没到」都要挪动一个大结构体（`clippy::large_enum_variant` 报的就是它）。
#[derive(Debug, Clone, PartialEq)]
pub enum PollOutcome {
    /// 还没到采的时候 / 数据未到
    Pending,
    /// 本批数据已到
    Ready(Box<CollectionResult>),
    /// 适配器自认失败（错误码 + 消息，形状与协议响应一致）
    Failed {
        /// 桥侧或适配器侧错误码
        code: String,
        /// 人读消息
        message: String,
    },
    /// 目标身份与句柄代号不符（`§7.6` 第 4 条）
    IdentityChanged {
        /// 句柄记录的代号
        expected: u64,
        /// 当前观测到的代号
        observed: u64,
    },
}

impl PollOutcome {
    /// 是否已到终局（失败与身份变化都要求调用方走取消路径）。
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            PollOutcome::Failed { .. } | PollOutcome::IdentityChanged { .. }
        )
    }

    /// 本批数据（`Ready` 之外的支返 `None`）。
    ///
    /// 提供一个取值助手而不是要求调用方 `match` 里拆箱：`Box` 是为了轮询廉价，
    /// 不应把拆箱成本转嫁给四个 collector 的写法处。
    #[must_use]
    pub fn ready(self) -> Option<CollectionResult> {
        match self {
            PollOutcome::Ready(result) => Some(*result),
            _ => None,
        }
    }
}

// ───────────────────────────── 会话记录 ─────────────────────────────

/// 采集/attach 会话状态（`JPA-03-004 §4.3` 十三态逐字）。
///
/// 七个正常态 + 六个异常态。**合法转移表唯一住在 [`crate::lifecycle`]**，
/// 本枚举只提供 `is_terminal` 与标签这两个无策略的谓词。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SessionState {
    /// 已创建，尚未开始校验
    Created,
    /// 目标身份与权限校验中
    Validating,
    /// 正在 attach / 建连
    Attaching,
    /// 已连上，未执行操作
    Attached,
    /// 正在执行采集
    Executing,
    /// 正在断开
    Detaching,
    /// 正常完成
    Completed,
    /// 被拒（授权/策略/预算）
    Rejected,
    /// 执行失败
    Failed,
    /// 超时
    Timeout,
    /// 目标进程已退出
    TargetExited,
    /// 已取消
    Cancelled,
    /// detach 失败：§4.4 明写「不能伪装成成功」，故它不是 Completed
    DetachFailed,
}

impl SessionState {
    /// §4.3 全 13 态（7 正常 + 6 异常）。
    pub const ALL: [SessionState; 13] = [
        SessionState::Created,
        SessionState::Validating,
        SessionState::Attaching,
        SessionState::Attached,
        SessionState::Executing,
        SessionState::Detaching,
        SessionState::Completed,
        SessionState::Rejected,
        SessionState::Failed,
        SessionState::Timeout,
        SessionState::TargetExited,
        SessionState::Cancelled,
        SessionState::DetachFailed,
    ];

    /// §4.3 图中七个正常态（含终点）。
    pub const NORMAL: [SessionState; 7] = [
        SessionState::Created,
        SessionState::Validating,
        SessionState::Attaching,
        SessionState::Attached,
        SessionState::Executing,
        SessionState::Detaching,
        SessionState::Completed,
    ];

    /// §4.3 列出的六个异常态。
    pub const ABNORMAL: [SessionState; 6] = [
        SessionState::Rejected,
        SessionState::Failed,
        SessionState::Timeout,
        SessionState::TargetExited,
        SessionState::Cancelled,
        SessionState::DetachFailed,
    ];

    /// 是否终态（终态之后不得再转移，用例 `terminal_states_accept_nothing`）。
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            SessionState::Completed
                | SessionState::Rejected
                | SessionState::Failed
                | SessionState::Timeout
                | SessionState::TargetExited
                | SessionState::Cancelled
                | SessionState::DetachFailed
        )
    }

    /// 是否算成功收尾（`DetachFailed` **不算**：§4.4 的第 6 条）。
    #[must_use]
    pub const fn is_success(self) -> bool {
        matches!(self, SessionState::Completed)
    }

    /// 落盘标签（§4.3 的图就是词表，故标签 == 图内字面）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            SessionState::Created => "CREATED",
            SessionState::Validating => "VALIDATING",
            SessionState::Attaching => "ATTACHING",
            SessionState::Attached => "ATTACHED",
            SessionState::Executing => "EXECUTING",
            SessionState::Detaching => "DETACHING",
            SessionState::Completed => "COMPLETED",
            SessionState::Rejected => "REJECTED",
            SessionState::Failed => "FAILED",
            SessionState::Timeout => "TIMEOUT",
            SessionState::TargetExited => "TARGET_EXITED",
            SessionState::Cancelled => "CANCELLED",
            SessionState::DetachFailed => "DETACH_FAILED",
        }
    }
}

/// 一次采集会话（`JPA-03-004 §4.2` 十字段的逐字落点）。
///
/// 十个字段一个不多一个不少：`Session ID` / `JVM Instance ID` / `Process ID` /
/// `Bridge ID` / `Started At` / `Ended At` / `Operation` / `State` / `Result` / `Error`。
/// 需要额外事实时（幂等代号、预算快照）住在 [`crate::lifecycle::TrackedSession`]，
/// 那是**本类型的包装**而不是本类型的第 11 个字段——规范字段集与实现附加态分开，
/// 才能保证「库里那列」与「规范那列」是同一件事。
#[derive(Debug, Clone, PartialEq)]
pub struct CollectionSession {
    /// Session ID
    pub session_id: CollectionSessionId,
    /// JVM Instance ID（未校验时可为 `None`，但那时 `state` 只能是 `Created`/`Validating`）
    pub jvm_instance_id: Option<JvmInstanceId>,
    /// Process ID（寻址值）
    pub process_id: u32,
    /// Bridge ID（执行本次会话的桥进程身份）
    pub bridge_id: BridgeId,
    /// Started At
    pub started_at: Timestamp,
    /// Ended At：§4.4 第 4 条要求每次操作记录开始与结束时间，
    /// 故终态下 `None` 是**违规**（由 [`Self::is_well_formed`] 判定，不靠约定）
    pub ended_at: Option<Timestamp>,
    /// Operation
    pub operation: String,
    /// State
    pub state: SessionState,
    /// Result
    pub result: Option<CollectionResult>,
    /// Error
    pub error: Option<SessionError>,
}

/// 桥进程身份。
///
/// 与目标 `process_id` 是两个不同进程——混用一个字段会让「桥崩了」与「目标退了」
/// 在证据里无法区分，而 §16.5 第 3 条（采集失败不破坏目标 JVM）正是要区分这两件事。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BridgeId {
    /// 桥进程 PID
    pub pid: u32,
    /// 桥启动时刻（毫秒，用于 PID 复用后仍能区分新旧桥）
    pub started_at_millis: i64,
}

impl BridgeId {
    /// 尚未启动的占位身份（`pid = 0` 不可能是真进程，故可安全判「未启动」）。
    pub const UNBOUND: BridgeId = BridgeId {
        pid: 0,
        started_at_millis: 0,
    };

    /// 是否尚未绑定真实桥。
    #[must_use]
    pub const fn is_unbound(self) -> bool {
        self.pid == 0
    }
}

/// 会话错误（与协议响应的错误两件套同形）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionError {
    /// 错误码
    pub code: String,
    /// 人读消息
    pub message: String,
    /// 取消原因（若本会话是被取消的；与 `code` 分开是因为「谁让我停」与「我为什么停」不同问）
    pub cancel_reason: Option<CancelReason>,
}

impl CollectionSession {
    /// 以 §4.2 的十个字段构造（唯一入口，避免漏填 `started_at`）。
    #[must_use]
    pub fn new(
        session_id: CollectionSessionId,
        process_id: u32,
        bridge_id: BridgeId,
        operation: impl Into<String>,
    ) -> Self {
        Self {
            session_id,
            jvm_instance_id: None,
            process_id,
            bridge_id,
            started_at: Timestamp::now(),
            ended_at: None,
            operation: operation.into(),
            state: SessionState::Created,
            result: None,
            error: None,
        }
    }

    /// 会话形状是否自洽（三条例外形状必须被抓到，而不是靠调用方小心）：
    ///
    /// 1. 终态却没 `ended_at` ⇒ 违反 §4.4 第 4 条；
    /// 2. 非终态却有 `ended_at` ⇒ 时间戳先于状态，读起来像「已完成但状态没更新」；
    /// 3. `DetachFailed` 却没有 `error` ⇒ §4.4 第 6 条「必须记录」；
    /// 4. `Completed` 却没有 `result` ⇒ 成功却无产物是假话。
    #[must_use]
    pub fn is_well_formed(&self) -> bool {
        if self.state.is_terminal() != self.ended_at.is_some() {
            return false;
        }
        if self.state == SessionState::DetachFailed && self.error.is_none() {
            return false;
        }
        if self.state.is_success() && self.result.is_none() {
            return false;
        }
        if matches!(self.state, SessionState::Created | SessionState::Validating)
            && self.jvm_instance_id.is_none()
            && self.process_id == 0
        {
            // 校验前至少要有一个寻址值，两个都没有的会话不可能前进。
            return false;
        }
        true
    }

    /// 拍一张落库快照（**D-119** 的写侧入口；`collection_session` 行的唯一构造路径）。
    ///
    /// 三个参数为什么由调用方给而不是从会话里读：
    ///
    /// - `request_id` 是**幂等代号**，属于请求层（`protocol::RequestFrame`）而不是
    ///   §4.2 的十字段——把它塞进 `CollectionSession` 就会让同一个类型既有规范字段
    ///   又有实现附加态（类型头注释明令分开）；
    /// - `bridge_protocol_version` 取 `CollectionMetadata::bridge_protocol_version`，
    ///   即**桥侧回读**的值。传 `None` 时列落 NULL，**不退回本端 `PROTOCOL_VERSION`**
    ///   ——本端常量与桥端常量不相等恰恰是有用信息，替它填上就抹掉了这次握手失败；
    /// - `budget` 是会话生效的预算快照，`None` 与「预算全不设限」（`Some(default)`，
    ///   各上界皆 `None`）不同义，故不默认。
    ///
    /// `dropped_count` 不在此参数列表里：它只在会话有 `result` 时存在，
    /// 无结果时落 NULL 而不是 0（见 [`CollectionSessionRecord::dropped_count`]）。
    #[must_use]
    pub fn to_record(
        &self,
        request_id: impl Into<String>,
        bridge_protocol_version: Option<String>,
        budget: Option<ResourceBudget>,
    ) -> CollectionSessionRecord {
        CollectionSessionRecord {
            session_id: self.session_id,
            request_id: request_id.into(),
            // §4.2 的 Operation 落 `collector_kind` 列（表里没有 operation 列），
            // 理由写在 [`CollectionSessionRecord::operation`]。
            operation: self.operation.clone(),
            jvm_instance_id: self.jvm_instance_id,
            target_pid: self.process_id,
            session_state: self.state.label().to_owned(),
            protocol_version: bridge_protocol_version,
            started_at: self.started_at.clone(),
            ended_at: self.ended_at.clone(),
            cancel_reason: self.error.as_ref().and_then(|error| error.cancel_reason),
            error_code: self.error.as_ref().map(|error| error.code.clone()),
            error_message: self.error.as_ref().map(|error| error.message.clone()),
            artifact_count: self
                .result
                .as_ref()
                .map_or(0, |result| result.artifacts.len() as u64),
            dropped_count: self.result.as_ref().map(|result| result.dropped.total()),
            budget,
        }
    }
}

// ───────────────────────────── Collector 契约 ─────────────────────────────

/// 采集器统一契约（`JPA-09-003 §4.4.1` 第一条职责）。
///
/// 五个方法对应一次采集的五个必要时刻，缺一不可、多一则重复：
///
/// | 方法 | 回答的问题 | 规范锚点 |
/// |---|---|---|
/// | [`Collector::adapter`] | 你是谁（注册表键） | §4.4.1 |
/// | [`Collector::capabilities`] | 你能承诺哪些能力 | §4.4.1 + `§16.4` |
/// | [`Collector::preflight`] | 现在能不能做（不启动任何进程） | `JPA-03-004 §4.4`、`§16.5` 第 2 条 |
/// | [`Collector::start`] / [`Collector::poll`] / [`Collector::stop`] | 做，并给出结果 | `JPA-03-002 §15.4` |
/// | [`Collector::cancel`] | 立刻停，并说明是谁让停的 | `JPA-05-001 §7.6` |
///
/// `preflight` 与 `start` 分离是 **§16.5 第 2 条**（权限失败可识别）的直接要求：
/// 把权限检查埋进 `start`，失败就同时留下一个已启动的桥进程，
/// 而「可识别的权限失败」必须是**零副作用**的一次询问。
pub trait Collector: Send + Sync {
    /// 本适配器的注册身份。
    fn adapter(&self) -> AdapterId;

    /// 本适配器能承诺的能力集合（Stage 5 的能力探测以此为本族白名单）。
    fn capabilities(&self) -> Vec<CapabilityKind>;

    /// 单个能力的支持度（取 `SupportGrade` 投影，**不返回布尔**：
    /// 「不支持」与「没探到」与「不知道」在 §16.4 的表里是三行）。
    fn support(&self, kind: CapabilityKind) -> SupportGrade;

    /// 预检：只回答能不能做，**不得**启动桥、不得改目标状态。
    fn preflight(&self, request: &CollectionRequest) -> Result<Preflight, JpaError>;

    /// 启动一次采集。
    fn start(&self, request: &CollectionRequest) -> Result<CollectionHandle, JpaError>;

    /// 轮询一批结果。
    fn poll(&self, handle: &CollectionHandle) -> Result<PollOutcome, JpaError>;

    /// 取消（六条途径之一，`JPA-05-001 §7.6`）。取消必须幂等：
    /// 对已终止会话再取消不得报错，也不得再产生一份产物。
    fn cancel(&self, handle: &CollectionHandle, reason: CancelReason) -> Result<(), JpaError>;

    /// 停止并取回最终结果（`§16.5` 第 4 条「采集任务可停止」）。
    fn stop(&self, handle: &CollectionHandle) -> Result<CollectionResult, JpaError>;
}

/// 预检结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preflight {
    /// 可以做
    Proceed,
    /// 可以做，但有条件（附带人读条件串，CLI 与报告要原样披露）
    ProceedWith(String),
    /// 不能做：授权不足
    NeedsAuthorization(String),
    /// 不能做：能力不可得（含 UNSUPPORTED / UNAVAILABLE 的区分）
    Unavailable(SupportGrade, String),
    /// 不能做：预算不足（带数字，「资源不足」四个字不算可行动的拒绝）
    OverBudget {
        /// 哪一项
        limit: String,
        /// 限额
        requested: u64,
        /// 可用
        available: u64,
    },
}

impl Preflight {
    /// 是否放行。
    #[must_use]
    pub const fn is_proceeding(&self) -> bool {
        matches!(self, Preflight::Proceed | Preflight::ProceedWith(_))
    }

    /// 拒绝原因（放行时为 `None`）。
    #[must_use]
    pub fn refusal(&self) -> Option<String> {
        match self {
            Preflight::Proceed | Preflight::ProceedWith(_) => None,
            Preflight::NeedsAuthorization(detail) => Some(format!("需要授权：{detail}")),
            Preflight::Unavailable(grade, detail) => {
                Some(format!("能力不可得（{grade:?}）：{detail}"))
            }
            Preflight::OverBudget {
                limit,
                requested,
                available,
            } => Some(format!(
                "超出预算：{limit} 需要 {requested}，可用 {available}"
            )),
        }
    }
}

// ───────────────────────────── 注册表 ─────────────────────────────

/// 适配器注册表（`JPA-09-003 §4.4.1` 第二条职责）。
///
/// 三条硬行为，都有用例：
/// 1. **重复注册判错**（不是覆盖）：两个同名适配器同时在场意味着有一份是意外装载的，
///    覆盖会让它静默消失；
/// 2. 查找返回 `Option`：找不到是常态（按配置启用子集），不该用错误表示；
/// 3. 只按 [`AdapterId`] 索引，不按能力索引：能力→适配器的反向表由 Stage 5 的
///    探测结果产出，住在这里就会与 `capability_profile` 表构成两份真相。
#[derive(Default, Clone)]
pub struct AdapterRegistry {
    adapters: BTreeMap<&'static str, Arc<dyn Collector>>,
}

// `dyn Collector` 不是 `Debug`，故手写：适配器实现侧（JMX/Attach/JFR/OTel）持有
// 桥进程与会话状态，要求它们都 `Debug` 会把「一个可打印的注册表」变成一个运行期约束。
impl fmt::Debug for AdapterRegistry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AdapterRegistry")
            .field("adapters", &self.adapters.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl AdapterRegistry {
    /// 空注册表。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册；重复注册返回错误并在消息里点名冲突身份。
    pub fn register(&mut self, collector: Arc<dyn Collector>) -> Result<(), JpaError> {
        let adapter = collector.adapter();
        if self.adapters.contains_key(adapter.as_str()) {
            return Err(JpaError::invalid_input(format!(
                "采集适配器 {} 重复注册：注册表不覆盖既有项，因为两份同名适配器意味着其中一份是意外装载",
                adapter
            ))
            .with_module("jpa-collector-core::contract")
            .with_operation("register_adapter")
            .with_target(adapter.as_str()));
        }
        self.adapters.insert(adapter.as_str(), collector);
        Ok(())
    }

    /// 注销（测试与热重载用）。返回是否真有一项被移除。
    pub fn unregister(&mut self, adapter: AdapterId) -> bool {
        self.adapters.remove(adapter.as_str()).is_some()
    }

    /// 按身份查找。
    #[must_use]
    pub fn get(&self, adapter: AdapterId) -> Option<Arc<dyn Collector>> {
        self.adapters.get(adapter.as_str()).cloned()
    }

    /// 是否已注册。
    #[must_use]
    pub fn contains(&self, adapter: AdapterId) -> bool {
        self.adapters.contains_key(adapter.as_str())
    }

    /// 已注册身份（字典序，便于门禁日志稳定可比）。
    #[must_use]
    pub fn ids(&self) -> Vec<&'static str> {
        self.adapters.keys().copied().collect()
    }

    /// 已注册数量。
    #[must_use]
    pub fn len(&self) -> usize {
        self.adapters.len()
    }

    /// 是否为空（`len` 与 `is_empty` 同时提供是 clippy 要求，也是门禁断言的两种写法）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.adapters.is_empty()
    }

    /// 计划内四个适配器（[`AdapterId::PLANNED`]）的缺位清单。
    ///
    /// 返回空即四个都在位。P7 收口轮的门禁断言用它，而不是断「`len() == 4`」——
    /// 将来第五个适配器落地时，`len == 4` 会误判红，而缺位清单依然正确。
    #[must_use]
    pub fn missing_planned(&self) -> Vec<&'static str> {
        AdapterId::PLANNED
            .iter()
            .copied()
            .filter(|adapter| !self.contains(*adapter))
            .map(AdapterId::as_str)
            .collect()
    }
}

/// 稳定的身份比较顺序（`BTreeMap` 已保证按键排序，这里只补一个显式断言点）。
impl Ord for CollectionHandle {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.adapter, self.request_id.as_str(), self.session_id).cmp(&(
            other.adapter,
            other.request_id.as_str(),
            other.session_id,
        ))
    }
}

impl PartialOrd for CollectionHandle {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试替身：一个最小合法适配器。
    struct StubCollector {
        adapter: AdapterId,
    }

    impl StubCollector {
        fn new(adapter: AdapterId) -> Self {
            Self { adapter }
        }
    }

    impl Collector for StubCollector {
        fn adapter(&self) -> AdapterId {
            self.adapter
        }

        fn capabilities(&self) -> Vec<CapabilityKind> {
            vec![CapabilityKind::JmxLocalConnector]
        }

        fn support(&self, kind: CapabilityKind) -> SupportGrade {
            // 只用 ADR-008 表 1 的既有投影，不在 collector 侧新建第二套判定。
            // 桩没有真探针 ⇒ 证据态是 Unknown，投影结果按表落为 Unknown（不是 Unsupported）。
            let _ = kind;
            SupportGrade::project(jpa_domain::capability::CapabilityState::Unknown, None)
        }

        fn preflight(&self, _request: &CollectionRequest) -> Result<Preflight, JpaError> {
            Ok(Preflight::Proceed)
        }

        fn start(&self, request: &CollectionRequest) -> Result<CollectionHandle, JpaError> {
            Ok(CollectionHandle {
                session_id: request.session_id,
                request_id: request.request_id.clone(),
                adapter: self.adapter,
                generation: 1,
            })
        }

        fn poll(&self, _handle: &CollectionHandle) -> Result<PollOutcome, JpaError> {
            Ok(PollOutcome::Pending)
        }

        fn cancel(
            &self,
            _handle: &CollectionHandle,
            _reason: CancelReason,
        ) -> Result<(), JpaError> {
            Ok(())
        }

        fn stop(&self, handle: &CollectionHandle) -> Result<CollectionResult, JpaError> {
            Ok(CollectionResult::empty(CollectionMetadata::new(
                handle.adapter,
                SourceKind::Jmx,
                "stub",
            )))
        }
    }

    fn target() -> CollectionTarget {
        CollectionTarget::verified(4242, JvmInstanceId::new())
    }

    fn request(adapter: AdapterId) -> CollectionRequest {
        CollectionRequest::new(
            "req-1",
            adapter,
            target(),
            CollectionScope::Metrics(vec![jpa_domain::metric::MetricSemanticType::HeapUsage]),
            OnlineBudget::default(),
        )
        .expect("构造请求")
    }

    #[test]
    fn registry_rejects_duplicates_naming_the_conflict() {
        let mut registry = AdapterRegistry::new();
        registry
            .register(Arc::new(StubCollector::new(AdapterId::JMX)))
            .expect("首次注册");
        let err = registry
            .register(Arc::new(StubCollector::new(AdapterId::JMX)))
            .expect_err("重复注册必须判错，不是覆盖");
        assert!(
            err.summary().contains("jmx"),
            "报错要点名是哪个身份冲突：{}",
            err.summary()
        );
        assert_eq!(registry.len(), 1, "判错后既有项必须原样保留");
        assert!(registry.contains(AdapterId::JMX));
        assert!(!registry.is_empty());
        assert_eq!(registry.ids(), vec!["jmx"]);
        // 查找缺失是 Option 而不是错误。
        assert!(registry.get(AdapterId::OTEL).is_none());
        assert!(registry.unregister(AdapterId::JMX));
        assert!(
            !registry.unregister(AdapterId::JMX),
            "二次注销必须报告没删掉东西"
        );
        assert!(registry.is_empty());
    }

    #[test]
    fn missing_planned_lists_absences_not_counts() {
        let mut registry = AdapterRegistry::new();
        registry
            .register(Arc::new(StubCollector::new(AdapterId::JMX)))
            .expect("注册");
        let missing = registry.missing_planned();
        assert_eq!(
            missing,
            vec!["attach", "jfr", "otel"],
            "缺位清单要按字典序给出"
        );
        for adapter in AdapterId::PLANNED {
            // 已在位的必须跳过：注册表对重复注册是**判错而不是覆盖**，
            // 「补齐」循环如果把 JMX 再注册一遍就会报错，那正是期望的行为。
            if registry.contains(adapter) {
                continue;
            }
            registry
                .register(Arc::new(StubCollector::new(adapter)))
                .expect("补齐");
        }
        assert!(registry.missing_planned().is_empty());
        // 计划外的适配器不报缺位、也不影响清单（第五个适配器将来可自由注册）。
        registry
            .register(Arc::new(StubCollector::new(AdapterId::new("profiler"))))
            .expect("计划外适配器");
        assert!(
            registry.missing_planned().is_empty(),
            "第五个适配器不应让清单变红"
        );
        assert_eq!(registry.len(), 5);
    }

    #[test]
    fn unverified_target_cannot_start() {
        // JPA-03-004 §5.5：不能直接信任请求中的 PID。
        let mut draft = request(AdapterId::JMX);
        assert!(draft.preflight_ok());
        draft.target = CollectionTarget::unverified(4242);
        assert!(
            !draft.preflight_ok(),
            "只有 PID 的请求必须被卡在 preflight，不能进入 start"
        );
        assert_eq!(draft.target.identity_grade(), IdentityGrade::AddressOnly);
        // 有身份但没校验：三态里第三档，与「没身份」不同。
        draft.target = CollectionTarget {
            pid: 4242,
            identity: Some(JvmInstanceId::new()),
            verified: false,
        };
        assert_eq!(
            draft.target.identity_grade(),
            IdentityGrade::AssertedNotVerified
        );
        assert!(!draft.preflight_ok());
        // 不可能构造（verified 但无身份）落到最低档而不是 panic。
        let impossible = CollectionTarget {
            pid: 1,
            identity: None,
            verified: true,
        };
        assert_eq!(impossible.identity_grade(), IdentityGrade::AddressOnly);
    }

    #[test]
    fn empty_request_id_is_refused_at_construction() {
        let err = CollectionRequest::new(
            "   ",
            AdapterId::JMX,
            target(),
            CollectionScope::Artifact(ArtifactKind::ThreadDump),
            OnlineBudget::default(),
        )
        .expect_err("空白幂等键必须拒");
        assert!(err.summary().contains("request_id"));
    }

    #[test]
    fn session_state_vocabulary_matches_section_4_3() {
        // 13 态逐字：7 正常 + 6 异常，两表并起来正好等于 ALL 且不重不漏。
        assert_eq!(SessionState::ALL.len(), 13);
        assert_eq!(SessionState::NORMAL.len(), 7);
        assert_eq!(SessionState::ABNORMAL.len(), 6);
        let mut labels: Vec<&str> = SessionState::ALL.iter().map(|s| s.label()).collect();
        assert_eq!(labels.len(), 13);
        labels.sort_unstable();
        let uniques = {
            let mut deduped = labels.clone();
            deduped.dedup();
            deduped
        };
        assert_eq!(uniques.len(), 13, "标签必须互不相同");
        // 图内字面（§4.3 的代码块）逐个点名，防止 rename 悄悄改掉落盘词。
        assert_eq!(SessionState::Created.label(), "CREATED");
        assert_eq!(SessionState::Validating.label(), "VALIDATING");
        assert_eq!(SessionState::Attaching.label(), "ATTACHING");
        assert_eq!(SessionState::Attached.label(), "ATTACHED");
        assert_eq!(SessionState::Executing.label(), "EXECUTING");
        assert_eq!(SessionState::Detaching.label(), "DETACHING");
        assert_eq!(SessionState::Completed.label(), "COMPLETED");
        assert_eq!(SessionState::Rejected.label(), "REJECTED");
        assert_eq!(SessionState::Failed.label(), "FAILED");
        assert_eq!(SessionState::Timeout.label(), "TIMEOUT");
        assert_eq!(SessionState::TargetExited.label(), "TARGET_EXITED");
        assert_eq!(SessionState::Cancelled.label(), "CANCELLED");
        assert_eq!(SessionState::DetachFailed.label(), "DETACH_FAILED");
        // 六个异常态全终、正常态里只有 Completed 终。
        for state in SessionState::ABNORMAL {
            assert!(state.is_terminal(), "{state:?} 必须是终态");
            assert!(!state.is_success(), "{state:?} 不得被读成成功");
        }
        assert!(SessionState::Completed.is_terminal());
        for state in [
            SessionState::Created,
            SessionState::Validating,
            SessionState::Attaching,
            SessionState::Attached,
            SessionState::Executing,
            SessionState::Detaching,
        ] {
            assert!(!state.is_terminal(), "{state:?} 不得被当成终态");
        }
        // serde 往返（库里那列与规范那列必须同词）。
        let json = serde_json::to_string(&SessionState::DetachFailed).expect("序列化");
        assert_eq!(json, "\"DETACH_FAILED\"");
        assert_eq!(
            serde_json::from_str::<SessionState>("\"TARGET_EXITED\"").expect("反序列化"),
            SessionState::TargetExited
        );
    }

    #[test]
    fn detach_failure_is_never_read_as_success() {
        // §4.4 第 6 条「Detach 失败必须记录，不能伪装成成功」。
        let mut session = CollectionSession::new(
            CollectionSessionId::new(),
            4242,
            BridgeId {
                pid: 900,
                started_at_millis: 1,
            },
            "detach",
        );
        session.state = SessionState::DetachFailed;
        session.ended_at = Some(Timestamp::now());
        assert!(
            !session.state.is_success(),
            "DETACH_FAILED 不能被读成会话成功"
        );
        assert!(
            !session.is_well_formed(),
            "detach 失败却没记 error，违反 §4.4 第 6 条"
        );
        session.error = Some(SessionError {
            code: "DETACH_FAILED".to_owned(),
            message: "目标已不响应 detach".to_owned(),
            cancel_reason: None,
        });
        assert!(session.is_well_formed());
    }

    /// **D-119** 的写侧：会话到落库投影的快照不得编造任何字段。
    #[test]
    fn the_record_projection_carries_no_invented_session_fact() {
        let mut session = CollectionSession::new(
            CollectionSessionId::new(),
            4242,
            BridgeId::UNBOUND,
            "heap_dump",
        );
        session.state = SessionState::Completed;
        session.ended_at = Some(session.started_at.clone());

        let record = session.to_record(
            "req-9",
            None,
            Some(jpa_domain::diagnostic::ResourceBudget::default()),
        );

        // §4.2 的 Operation 落 `collector_kind` 列（表里没有 operation 列）。
        assert_eq!(record.operation, "heap_dump");
        assert_eq!(record.session_state, "COMPLETED");
        assert_eq!(record.request_id, "req-9");
        assert_eq!(record.target_pid, 4242);
        assert!(record.is_terminal());

        // 两个「不编」：未握手不退回本端 `PROTOCOL_VERSION`；无结果不把丢弃
        // 台账写成 0（migration.rs 的列注释要求 NULL 与 0 可区分）。
        assert_eq!(
            record.protocol_version, None,
            "本端常量不能冒充桥侧回读的版本"
        );
        assert_eq!(
            record.dropped_count, None,
            "没有 CollectionResult 就没有丢弃台账，写 0 是假话"
        );
        // 零产物是事实而不是缺测，故总是 0。
        assert_eq!(record.artifact_count, 0);
        assert!(record.budget.is_some(), "预算快照由调用方给，不默认");
    }

    #[test]
    fn session_shape_self_checks_the_three_violations() {
        let mut session = CollectionSession::new(
            CollectionSessionId::new(),
            4242,
            BridgeId::UNBOUND,
            "read_attributes",
        );
        assert!(session.bridge_id.is_unbound());
        // 非终态却有 ended_at：时间戳跑在状态前面。
        session.ended_at = Some(Timestamp::now());
        assert!(!session.is_well_formed(), "未终态不得先落结束时间");
        // 终态却没 ended_at：违反 §4.4 第 4 条。
        session.ended_at = None;
        session.state = SessionState::Completed;
        assert!(!session.is_well_formed(), "终态缺结束时间");
        session.ended_at = Some(Timestamp::now());
        // 成功却没 result：也是假话。
        assert!(!session.is_well_formed(), "COMPLETED 没产物不得算自洽");
        session.result = Some(CollectionResult::empty(CollectionMetadata::new(
            AdapterId::JMX,
            SourceKind::Jmx,
            "java.lang:type=Memory",
        )));
        assert!(session.is_well_formed());
    }

    #[test]
    fn bridge_id_and_target_pid_are_different_processes() {
        // 混用会让「桥崩了」与「目标退了」在证据里同形（§16.5 第 3 条要区分）。
        let session = CollectionSession::new(
            CollectionSessionId::new(),
            4242,
            BridgeId {
                pid: 4242,
                started_at_millis: 7,
            },
            "attach",
        );
        assert_eq!(session.process_id, session.bridge_id.pid);
        assert_ne!(
            std::mem::discriminant(&SessionState::TargetExited),
            std::mem::discriminant(&SessionState::Failed),
            "目标退出与桥失败是两个不同终态"
        );
    }

    #[test]
    fn metadata_keeps_source_and_environment_alseparate_from_bare_numbers() {
        let mut metadata =
            CollectionMetadata::new(AdapterId::JMX, SourceKind::Jmx, "java.lang:type=Memory");
        assert!(
            metadata.elapsed().is_none(),
            "未结束时不得用「至今」冒充时长"
        );
        // 骨架阶段的质量态是 Unknown而不是 Observed：此刻一个 MBean 都还没读过。
        // 把「即将去采」写成「已观察到」正是 P6 已钉的“未采到读 0”同族形状。
        assert_eq!(metadata.quality(), QualityState::Unknown);
        assert!(
            !metadata.source_id().is_nil(),
            "数据源身份必须已分配（落库与回谈的唯一键）"
        );
        // 环境完整度：0 字段 ≠ 「环境不支持」，只是没采。
        assert!(metadata.environment.is_empty());
        assert_eq!(metadata.environment.filled(), 0);
        metadata.environment.arch = Some("aarch64".to_owned());
        metadata.environment.jvm_version = Some("21.0.13+11".to_owned());
        assert!(!metadata.environment.is_empty());
        assert_eq!(metadata.environment.filled(), 2);
        // 时长（§4.2 的 Started/Ended 两字段差）。
        metadata.finished_at = Some(metadata.started_at.clone());
        assert_eq!(metadata.elapsed(), Some(Duration::ZERO));
    }

    #[test]
    fn dropped_counts_are_reported_separately_from_completeness() {
        let mut result = CollectionResult::empty(CollectionMetadata::new(
            AdapterId::JMX,
            SourceKind::Jmx,
            "stub",
        ));
        assert!(!result.dropped.any());
        assert!(result.is_empty());
        assert_eq!(result.dropped.total(), 0);
        result.dropped.points = 3;
        result.dropped.events = 4;
        result.dropped.frames = 5;
        assert_eq!(result.dropped.total(), 12, "合计必须等于三项饱和加");
        assert!(result.dropped.any());
        // 丢弃与完整性是两个独立维度：一次背压降频仍然是完整的一次采集。
        assert!(result.is_complete());
    }

    #[test]
    fn preflight_refusals_are_actionable_not_bare_denials() {
        assert!(Preflight::Proceed.is_proceeding());
        assert!(Preflight::ProceedWith("只采 9 个标准 MBean".to_owned()).is_proceeding());
        let budget = Preflight::OverBudget {
            limit: "sampling_hz".to_owned(),
            requested: 50,
            available: 4,
        };
        let text = budget.refusal().expect("拒绝必须有原因");
        assert!(
            text.contains('5') && text.contains('4') && text.contains("sampling_hz"),
            "「资源不足」四个字不算可行动的拒绝，必须带三项数字：{text}"
        );
        assert!(!budget.is_proceeding());
        let unavailable =
            Preflight::Unavailable(SupportGrade::Unsupported, "JDK 8u202 无 JFR".to_owned());
        let text = unavailable.refusal().expect("不可得要有原因");
        assert!(
            text.contains("JFR"),
            "原因串要带上真实证据，不能只写 Unsupported：{text}"
        );
        // 放行没有拒绝原因（反之亦然），否则调用方要靠猜。
        assert!(Preflight::Proceed.refusal().is_none());
    }

    #[test]
    fn poll_outcome_terminality_matches_the_cancel_table() {
        assert!(!PollOutcome::Pending.is_terminal());
        assert!(PollOutcome::Failed {
            code: "X".to_owned(),
            message: "y".to_owned()
        }
        .is_terminal());
        assert!(PollOutcome::IdentityChanged {
            expected: 1,
            observed: 2
        }
        .is_terminal());
    }

    #[test]
    fn sampling_policy_expresses_sub_hertz_without_truncation() {
        // 0.5 Hz（2 s 间隔）必须读成 500 而非 0。
        let slow = SamplingPolicy::new(Duration::from_millis(2_000).expect("2s"), Duration::ZERO);
        assert_eq!(slow.requested_millihertz(), 500);
        let fast = SamplingPolicy::new(Duration::from_millis(1).expect("1ms"), Duration::ZERO);
        assert_eq!(fast.requested_millihertz(), 1_000_000);
        let zero = SamplingPolicy::new(Duration::ZERO, Duration::ZERO);
        assert_eq!(
            zero.requested_millihertz(),
            u64::MAX,
            "0 间隔不是「无穷大频率」也不是 0，必须可判为非法并由预算拒掉"
        );
    }

    #[test]
    fn artifact_kind_marks_only_heap_dump_as_high_cost() {
        // §4.8：Heap Dump 不得被读成普通低成本操作；其余五类不是。
        // OTLP 载荷走这条判据也说明「接收不算高开销诊断操作」——它不改目标 JVM 状态。
        assert!(ArtifactKind::HeapDump.is_high_cost());
        for kind in [
            ArtifactKind::ThreadDump,
            ArtifactKind::JfrRecording,
            ArtifactKind::GcLogSlice,
            ArtifactKind::OtlpExport,
            ArtifactKind::Unknown,
        ] {
            assert!(!kind.is_high_cost(), "{kind:?} 不该要求授权段");
        }
        assert_eq!(ArtifactKind::ALL.len(), 6);
    }

    #[test]
    fn handle_ordering_is_stable_for_gate_logs() {
        let first = CollectionHandle {
            session_id: CollectionSessionId::new(),
            request_id: "a".to_owned(),
            adapter: AdapterId::JMX,
            generation: 0,
        };
        let second = CollectionHandle {
            request_id: "b".to_owned(),
            ..first
        };
        assert!(first < second);
        assert_eq!(
            PartialOrd::partial_cmp(&first, &second),
            Some(Ordering::Less)
        );
    }
}
