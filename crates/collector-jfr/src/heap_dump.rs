//! Heap Dump 诊断流程：授权 → 资源评估 → 执行 → 登记，**四段缺一不可**
//! （`JPA-03-007 §4.3~§4.5`、计划 §4.8 关键约束；P7 计划 §Stage 6；WP-P7-010）。
//!
//! # 本机实测（POC-14 G 臂，JDK 21.0.13.1 arm64 与 JDK 8u202 x86_64，同一夹具 `-Xmx128m`）
//!
//! 下面每一条都来自 `poc/reports/data/POC-14-G-arm-{jdk21,jdk8}.txt` 的原文（run3）。
//! 本模块的断言字面量与它们同源——**不凭直觉写期望**（同一纪律见 [`crate::recording`] 头注释）：
//!
//! 1. **成功回显的形状两臂不同**：
//!    - JDK 21 两行：`Dumping heap to <path> ...` + `Heap dump file created [4205500 bytes in 0.009 secs]`；
//!    - JDK 8u202 一行：`Heap dump file created`（**既没有路径也没有字节数**）。
//!    ⇒ 体积与路径**不能**依赖回显：登记段的体积权威是 `stat`，回显体积只是交叉核对项。
//! 2. **两类失败都是 rc=0**：`Unable to create <p>: File exists`、
//!    `Unable to create <p>: No such file or directory`（21 带前缀、8 只回裸
//!    `No such file or directory`）全都 rc=0。只有缺 filename 是 rc=1
//!    （`The argument 'filename' is mandatory.`）。⇒ 判据仍是 [`crate::command`] 的文本针表，
//!    且 `No such file or directory` 这条针是本轮实测补进去的（缺它就把「一个字节都没写」
//!    判成执行成功，登记段随之登记一个不存在的产物）。
//! 3. **`-overwrite` 与 `-gz=<n>` 在 8 上不存在**：8 臂回
//!    `java.lang.IllegalArgumentException: Unknown argument '<path>' in diagnostic command.`
//!    且 rc=1 —— 注意它把**整个路径**当成未知参数名回显，日志与报告里的这条文本必须脱敏。
//!    ⇒ 语句组装按 [`HeapDumpArm`] 的臂能力表裁剪，且**未探测 ≠ 支持**。
//! 4. **`-all` 显著更大**（实测）：8 臂 7 970 229 vs 默认 1 611 943（4.9×），
//!    21 臂 5 081 685 vs 4 206 297（1.2×）。⇒ 资源评估段在 `-all` 下**不得**沿用「按堆已用量估」，
//!    本模块改按堆上限估（垃圾对象也在产物里），并在披露里写明依据来自实测倍率而不是系数。
//! 5. **产物权限两臂都是 `0600`**（同 crate 的 JFR 产物是 `0644`）：堆转储含明文口令、密钥与
//!    业务数据，`0644` 在这里是**过宽**而不是「正常」⇒ 登记段按 [`DumpModePolicy`] 判并披露。
//! 6. **HPROF 版本头两臂不同**：21 = `JAVA PROFILE 1.0.2`，8 = `JAVA PROFILE 1.0.1`
//!    ⇒ 交接必须带版本号（[`HprofVersion`]），让 `parser-hprof` 自己分支，不在采集层猜
//!    兼容性。**但 16 字节不够**：两臂产物的 `head16` 同为 `…4520 312e 30` =
//!    `JAVA PROFILE 1.0`，末位数字在第 19~20 字节 ⇒ 取头必须 ≥ [`HPROF_HEAD_BYTES`]。
//! 7. **`-gz=1` 的产物是 gzip 而扩展名仍是 `.hprof`**：实测头 16 字节
//!    `1f8b0810 00000000 04004850 524f4620`（后四字节 `HPROF ` 是 gzip FNAME 字段里的原文件名）。
//!    ⇒ **按扩展名判可读性必然出错**（[`ArtifactEncoding::from_head`] 只看魔数）。
//!
//! # 为什么本模块不引用 `jpa-security` 的类型
//!
//! 计划 §Stage 1 的依赖表把本 crate 的允许依赖钉为 `collector-core + kernel + domain`
//! （架构守护 `collectors_do_not_reach_the_downstream_layers` 同口径），而 §Stage 6 要求
//! 授权段用到 `security::Capability::HeapDump` + `Approval`/`IssuedToken`。裁定（入口文档
//! D-173）：本段**消费**组合根给出的授权结论（[`jpa_domain::diagnostic::AuthorizationRef`]
//! 就是为此存在的领域侧引用：`token_ref`/`approval_ref`/`policy_version`），
//! 并只做**一致性校验**（本地那份 `two_person` 规则用于抓「调用方自相矛盾」，
//! 只会比 `security` 更严，不会更松）。真正的权威判定留在组合根调 `security::check_approval`。
//! 这样四段在本 crate 内是完整可测的，而依赖面不越表。
//!
//! # 三条实现纪律
//!
//! - **不足即拒并给数字**（计划 §4.8 原文）：所有拒绝消息必须带上当时那四个数
//!   （堆已用 / 堆上限 / 申请量 / 会话磁盘额度），事后才能回查判定依据；
//! - **不静默改语义**：`-all` 改变的是产物内容，臂不支持时**拒**而不是丢弃；
//!   `-overwrite`/`-gz` 改变的是产出方式，丢弃必须进披露；
//! - **不代写库**：本段只产出 [`HeapDumpArtifact`] 与 [`RawArtifactFields`] 载体，
//!   进 `raw_artifact`/`dataset` 由 `application` 组合根做（硬禁边见 [`crate`] 头注释）。

use std::path::PathBuf;

use jpa_collector_core::budget::{BudgetCheck, OnlineBudget};
use jpa_collector_core::contract::{ArtifactKind, ArtifactRef};
use jpa_domain::diagnostic::{AuthorizationRef, ImpactSeverity, TargetImpact};
use jpa_kernel::{DataSize, JpaError, Timestamp};

use crate::command::{quote_positional, JcmdOutcome, JcmdReply};
use crate::recording::{ArtifactPermissions, RecordingTransport};

/// 本模块的错误归属。
const MODULE: &str = "jpa-collector-jfr::heap_dump";

fn error(kind: JpaError, operation: &str) -> JpaError {
    kind.with_module(MODULE).with_operation(operation)
}

/// 计划 §4.8 的口径：heap dump 的默认语句超时（秒）。
///
/// 实测本机 `128m` 夹具的 dump 墙钟是 `93~264 ms`，但**这不能当超时**：一次几 GB 的堆
/// 要写几十秒。默认取 120 s，由组合根按目标堆上限继续抬档（[`crate::command::JcmdChannel::run_with_timeout`]
/// 的既有入口），超时后通道返回 `exit_code = None` 并杀掉 jcmd——**不取消目标侧的写文件**，
/// 这条事实必须进披露（[`HeapDumpRun::disclosures`]）。
pub const DEFAULT_DUMP_TIMEOUT_SECS: u64 = 120;

/// `-gz` 允许档位的上界（实测 21 臂接受 `-gz=1`；更大的档位未验证）。
pub const MAX_COMPRESSION_LEVEL: u32 = 9;

// ─────────────────────── 段 1：授权 ───────────────────────

/// 目标环境等级（**词表镜像** `security::EnvironmentLevel`，不依赖该 crate，见模块头）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TargetEnvironmentTier {
    /// 未知：按最严处理（等价于核心生产）
    Unknown,
    /// 本地开发
    Development,
    /// 测试
    Test,
    /// 预生产
    Staging,
    /// 生产
    Production,
    /// 核心生产
    CriticalProduction,
}

impl TargetEnvironmentTier {
    /// 全部取值（由宽到严，`UNKNOWN` 首位因为它不是「最宽」而是「最严」）。
    pub const ALL: [TargetEnvironmentTier; 6] = [
        TargetEnvironmentTier::Unknown,
        TargetEnvironmentTier::Development,
        TargetEnvironmentTier::Test,
        TargetEnvironmentTier::Staging,
        TargetEnvironmentTier::Production,
        TargetEnvironmentTier::CriticalProduction,
    ];

    /// 词表标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            TargetEnvironmentTier::Unknown => "UNKNOWN",
            TargetEnvironmentTier::Development => "DEVELOPMENT",
            TargetEnvironmentTier::Test => "TEST",
            TargetEnvironmentTier::Staging => "STAGING",
            TargetEnvironmentTier::Production => "PRODUCTION",
            TargetEnvironmentTier::CriticalProduction => "CRITICAL_PRODUCTION",
        }
    }

    /// 是否按生产对待（`UNKNOWN` 是**刻意**落在这里：环境不明时不得走宽松分支）。
    #[must_use]
    pub const fn is_production_like(self) -> bool {
        matches!(
            self,
            TargetEnvironmentTier::Production | TargetEnvironmentTier::CriticalProduction
        ) || matches!(self, TargetEnvironmentTier::Unknown)
    }

    /// 按标签反查（策略文件与 CLI 传参是字符串）。
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tier| tier.label() == text)
    }
}

/// 授权段的输入：组合根从 `security` 拿到的结论 + 审批痕迹。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeapDumpAuthorization {
    /// 授权/令牌引用（`security::IssuedToken` 的领域侧标识）
    pub grant: AuthorizationRef,
    /// 本次是否要求双人审批（由组合根按 `security::two_person_required` 给出）
    pub two_person_required: bool,
    /// 审批人标识（顺序即签署顺序，去重后才算「两方」）
    pub approvers: Vec<String>,
    /// 目标环境等级
    pub environment: TargetEnvironmentTier,
    /// 生效的风险等级标签（`R0~R4`，引用不复制枚举）
    pub risk_tier: Option<String>,
    /// 判定证据原文（供报告直接引用）
    pub evidence: String,
}

impl HeapDumpAuthorization {
    /// 本段绑定的能力标签（与 `security::Capability::HeapDump` 的 `label()` 同串）。
    pub const CAPABILITY_LABEL: &'static str = "HEAP_DUMP";

    /// 以授权引用构造（其余取最严初值：要求双人、环境未知、无审批人）。
    #[must_use]
    pub fn new(grant: AuthorizationRef) -> Self {
        Self {
            grant,
            // Heap Dump 属高危（`security::Capability::is_high_risk` 含 HeapDump），
            // 初值取「要求双人」而不是「单人」：宽松只能由调用方显式打开。
            two_person_required: true,
            approvers: Vec::new(),
            environment: TargetEnvironmentTier::Unknown,
            risk_tier: None,
            evidence: String::new(),
        }
    }

    /// 单人授权（开发/测试环境的显式降级）：**必须**给理由，否则本方法不可信。
    #[must_use]
    pub fn single_person(mut self, reason: impl Into<String>) -> Self {
        self.two_person_required = false;
        self.evidence = reason.into();
        self
    }

    /// 去重后的审批人数（忽略空白差异；同名重复签名不算两人）。
    #[must_use]
    pub fn distinct_approvers(&self) -> usize {
        let mut seen: Vec<String> = Vec::new();
        for approver in &self.approvers {
            let trimmed = approver.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !seen.iter().any(|held| held == trimmed) {
                seen.push(trimmed.to_string());
            }
        }
        seen.len()
    }

    /// 一致性校验：`security` 的规则是「核心生产或 R4 ⇒ 双人」（`approval.rs` 的
    /// `two_person_required`）。本模块复制的是**这条蕴含关系**，用来抓调用方自相矛盾的授权：
    /// 环境是核心生产却标 `two_person_required = false` 时必须拒——本地只会加严，不会放松。
    #[must_use]
    pub fn consistency_gap(&self) -> Option<String> {
        let must = matches!(self.environment, TargetEnvironmentTier::CriticalProduction)
            || self.risk_tier.as_deref() == Some("R4");
        if must && !self.two_person_required {
            return Some(format!(
                "环境 {} / 风险 {} 依规则必须双人审批，但授权标记为单人",
                self.environment.label(),
                self.risk_tier.as_deref().unwrap_or("UNKNOWN")
            ));
        }
        None
    }

    /// 段 1 判定：通过返回 `Ok(())`，否则给出可行动的拒绝原因（含数字）。
    pub fn check(&self) -> Result<(), JpaError> {
        if let Some(gap) = self.consistency_gap() {
            return Err(error(
                JpaError::permission_denied(format!(
                    "{gap}（能力 {}, authorization 与规则不一致，宁可拒绝也不按宽松侧执行）",
                    Self::CAPABILITY_LABEL
                )),
                "authorize",
            )
            .with_diagnostic("capability", Self::CAPABILITY_LABEL)
            .with_diagnostic("environment", self.environment.label()));
        }
        if !self.grant.is_granted() {
            return Err(error(
                JpaError::permission_denied(format!(
                    "Heap Dump 未获授权：`security` 侧既无 IssuedToken 也无 Approval 记录\
                     （能力 {} 属高危，`requires_approval` 恒真）",
                    Self::CAPABILITY_LABEL
                )),
                "authorize",
            )
            .with_diagnostic("capability", Self::CAPABILITY_LABEL)
            .with_diagnostic("environment", self.environment.label())
            .with_diagnostic("two_person_required", self.two_person_required.to_string()));
        }
        if self.two_person_required && self.distinct_approvers() < 2 {
            return Err(error(
                JpaError::permission_denied(format!(
                    "Heap Dump 需双人审批：实际不同审批人 {} 人（要求 2 人，已提交 {} 条签名）",
                    self.distinct_approvers(),
                    self.approvers.len()
                )),
                "authorize",
            )
            .with_diagnostic("capability", Self::CAPABILITY_LABEL)
            .with_diagnostic("approvers", self.distinct_approvers().to_string())
            .with_diagnostic("submitted", self.approvers.len().to_string()));
        }
        Ok(())
    }

    /// 披露项（通过路径也要留痕：环境/风险/单人还是双人）。
    #[must_use]
    pub fn disclosures(&self) -> Vec<String> {
        let mut notes = vec![format!(
            "授权：{}，环境 {}，风险 {}，{}",
            if self.grant.is_granted() {
                "已获授权"
            } else {
                "未获授权"
            },
            self.environment.label(),
            self.risk_tier.as_deref().unwrap_or("UNKNOWN"),
            if self.two_person_required {
                format!("双人（{} 人）", self.distinct_approvers())
            } else {
                "单人".to_string()
            }
        )];
        if self.grant.policy_version.is_none() {
            notes.push(
                "授权未记策略版本：事后改策略将无法复现当时的判定依据（JPA-05-008 审计口径）"
                    .to_string(),
            );
        }
        notes
    }
}

// ─────────────────────── 段 2：资源评估 ───────────────────────

/// 堆实测读数（由组合根从 JMX `MemoryMXBean` 或 `jcmd GC.heap_info` 取来）。
///
/// 本 crate **不**自己去采：JMX 通道住在 `collector-jmx`，而 collector 五兄弟互不可见
/// （计划 §Stage 1 依赖表）。这是「谁采谁给数」的分层结果，不是偷懒。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeapObservation {
    /// 已用堆字节
    pub used_bytes: u64,
    /// 堆上限字节（`-Xmx` 的实际生效值）
    pub max_bytes: u64,
}

impl HeapObservation {
    /// 读数是否自相矛盾（已用 > 上限意味着两个数来自不同时刻或不同来源，不可用于判定）。
    #[must_use]
    pub const fn is_conflicted(&self) -> bool {
        self.used_bytes > self.max_bytes
    }
}

/// 产物标志（对应实测的三个 `GC.heap_dump` 参数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeapDumpFlags {
    /// `-all`：含不可达对象（体积显著更大，见模块头第 4 条）
    pub include_garbage: bool,
    /// `-overwrite`：覆盖已存在文件（8 臂不支持）
    pub overwrite: bool,
    /// `-gz=<n>`：gzip 压缩（8 臂不支持；21 臂产物头是 gzip 魔数）
    pub compression: Option<u32>,
}

impl HeapDumpFlags {
    /// 无标志（默认形态）。
    pub const NONE: Self = Self {
        include_garbage: false,
        overwrite: false,
        compression: None,
    };

    /// 展开成 JVM 侧 token 序列（顺序固定，便于与实测语句逐字对照）。
    #[must_use]
    pub fn to_tokens(&self) -> Vec<String> {
        let mut tokens = Vec::new();
        if self.include_garbage {
            tokens.push("-all".to_string());
        }
        if self.overwrite {
            tokens.push("-overwrite".to_string());
        }
        if let Some(level) = self.compression {
            tokens.push(format!("-gz={level}"));
        }
        tokens
    }

    /// 档位越界检查（`-gz=10` 这类值 JVM 会怎么答**未实测**，因此本模块先自拒）。
    #[must_use]
    pub fn invalid_compression(&self) -> Option<u32> {
        self.compression
            .filter(|level| *level > MAX_COMPRESSION_LEVEL)
    }
}

/// 段 2 的输入请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeapDumpRequest {
    /// 落盘绝对路径（实测两臂都是位置参数，相对路径会在**目标 JVM 的 CWD** 解析）
    pub path: PathBuf,
    /// 允许的落点根目录（会话目录；`None` = 不校验，由上层自己承担）
    pub allowed_root: Option<PathBuf>,
    /// 标志
    pub flags: HeapDumpFlags,
    /// 目标线程数（进 `TargetImpact.affected_threads`；`None` = 未采到）
    pub thread_count: Option<u64>,
}

/// 体积估算依据（必须能被报告引用，不能只给一个数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeEstimateBasis {
    /// 默认形态：按堆已用量（不可达对象不在产物里）
    HeapUsed,
    /// `-all`：按堆上限（垃圾也在产物里，实测 4.9×/1.2× 倍率证明按 used 会低估）
    HeapMax,
    /// 无堆读数：按会话磁盘额度上界，并披露「无实测依据」
    BudgetCeiling,
}

impl SizeEstimateBasis {
    /// 人读依据串。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            SizeEstimateBasis::HeapUsed => "按堆已用量（-all 未开）",
            SizeEstimateBasis::HeapMax => "按堆上限（-all 含不可达对象）",
            SizeEstimateBasis::BudgetCeiling => "按会话磁盘额度上界（无堆实测读数）",
        }
    }
}

/// 段 2 的结论。
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceAssessment {
    /// 估算产物字节
    pub estimated_bytes: u64,
    /// 估算依据
    pub basis: SizeEstimateBasis,
    /// 堆已用（`None` = 未给读数）
    pub heap_used_bytes: Option<u64>,
    /// 堆上限
    pub heap_max_bytes: Option<u64>,
    /// 会话磁盘额度（来自预算，不是本模块发明的常量）
    pub session_disk_bytes: u64,
    /// 预算准入结论（含 §8.4 命中步骤与四个数字）
    pub budget: BudgetCheck,
    /// 压缩是否被计入估算（实测无依据 ⇒ 恒 `false`，见 [`ResourceAssessment::compression_note`]）
    pub compression_credited: bool,
}

impl ResourceAssessment {
    /// 是否放行（预算结论 + 申请量不超会话额度，两条都要成立）。
    #[must_use]
    pub fn admitted(&self) -> bool {
        self.budget.granted && self.estimated_bytes <= self.session_disk_bytes
    }

    /// 压缩不减申请量的事实必须说出来（`-gz` 只影响最终体积，写盘峰值与 GC 行为未实测）。
    #[must_use]
    pub fn compression_note(&self, flags: &HeapDumpFlags) -> Option<String> {
        let _ = self;
        flags.compression.map(|level| {
            format!(
                "-gz={level} 未折减申请量：压缩只改变产物字节数，**写盘峰值与耗时**在本机无实测\
                 依据（实测只有 21 臂产物 1 374 641 B 这一个点），按不压缩估是保守侧"
            )
        })
    }

    /// 拒绝消息里的四个数字（计划 §4.8「不足即拒并给数字」的字面落地）。
    #[must_use]
    pub fn numbers(&self) -> String {
        format!(
            "堆已用 {}，堆上限 {}，估算产物 {}，会话磁盘额度 {}",
            self.heap_used_bytes
                .map_or_else(|| "未采".to_string(), |value| value.to_string()),
            self.heap_max_bytes
                .map_or_else(|| "未采".to_string(), |value| value.to_string()),
            self.estimated_bytes,
            self.session_disk_bytes
        )
    }

    /// 披露项（含未放行时的判定细节）。
    #[must_use]
    pub fn disclosures(&self) -> Vec<String> {
        let mut notes = vec![format!(
            "资源评估：估算 {} 字节，依据「{}」，{}",
            self.estimated_bytes,
            self.basis.label(),
            self.numbers()
        )];
        if self.heap_used_bytes.is_none() {
            notes.push(
                "堆读数缺失：本段按会话额度上界估，结论强度不足（不得当成实测通过）".to_string(),
            );
        }
        if self.budget.memory_suspicious {
            notes.push("RSS 双源可疑（按保守值判定，见 collector-core::budget）".to_string());
        }
        if !self.budget.granted {
            notes.push(format!(
                "预算准入未通过（§8.4 step {}）：{}",
                self.budget.step, self.budget.detail
            ));
        }
        if !self.compression_credited {
            notes.push("压缩未折减申请量（无实测依据）".to_string());
        }
        notes
    }
}

/// 段 2：算体积并走预算准入。
///
/// 三条硬规则：
/// 1. 路径必须是绝对路径且（给了 `allowed_root` 时）落在其内——heap dump 的落点解析发生在
///    **目标 JVM 的 CWD**，相对路径会把产物写到会话目录之外；
/// 2. 堆读数自相矛盾（`used > max`）即拒，不择一信任；
/// 3. 拒绝必须带数字（[`ResourceAssessment::numbers`]），且预算未准入时原样保留
///    [`BudgetCheck::detail`]（那里已有 §8.4 的七步判定痕迹）。
pub fn assess(
    request: &HeapDumpRequest,
    budget: &OnlineBudget,
    heap: Option<&HeapObservation>,
) -> Result<ResourceAssessment, JpaError> {
    if !request.path.is_absolute() {
        return Err(error(
            JpaError::invalid_input(format!(
                "GC.heap_dump 的落点必须是绝对路径：相对路径会在**目标 JVM 的工作目录**里解析\
                 （不是本端目录）：{}",
                request.path.display()
            )),
            "assess",
        ));
    }
    if let Some(root) = &request.allowed_root {
        if !request.path.starts_with(root) {
            let root_text = root.display().to_string();
            return Err(error(
                JpaError::permission_denied(format!(
                    "Heap Dump 落点不在允许的会话目录内：请求 {}，允许根 {root_text}",
                    request.path.display()
                )),
                "assess",
            )
            .with_diagnostic("allowed_root", root_text));
        }
    }
    if let Some(level) = request.flags.invalid_compression() {
        return Err(error(
            JpaError::invalid_input(format!(
                "压缩档位 {level} 超出已验证范围 0~{MAX_COMPRESSION_LEVEL}（该档位 JVM 行为未实测，\
                 不猜）"
            )),
            "assess",
        ));
    }
    if let Some(observation) = heap {
        if observation.is_conflicted() {
            return Err(error(
                JpaError::invalid_input(format!(
                    "堆读数自相矛盾：已用 {} > 上限 {}（两数来自不同时刻或不同来源，不足以支撑\
                     「不足即拒」的判定）",
                    observation.used_bytes, observation.max_bytes
                )),
                "assess",
            )
            .with_diagnostic("used", observation.used_bytes.to_string())
            .with_diagnostic("max", observation.max_bytes.to_string()));
        }
    }
    let (estimated_bytes, basis) = match heap {
        Some(observation) if request.flags.include_garbage => {
            (observation.max_bytes, SizeEstimateBasis::HeapMax)
        }
        Some(observation) => (observation.used_bytes, SizeEstimateBasis::HeapUsed),
        None => (budget.session_disk_bytes, SizeEstimateBasis::BudgetCeiling),
    };
    let parent = request.path.parent();
    let check = budget.admit_session(parent)?;
    Ok(ResourceAssessment {
        estimated_bytes,
        basis,
        heap_used_bytes: heap.map(|observation| observation.used_bytes),
        heap_max_bytes: heap.map(|observation| observation.max_bytes),
        session_disk_bytes: budget.session_disk_bytes,
        budget: check,
        compression_credited: false,
    })
}

/// 段 2 的拒绝转错误（放行时 `None`）。
///
/// 单独成函数是为了让「评估不过」与「预算不过」在错误码上可区分：前者是本端输入
/// 问题（`InvalidInput`），后者是资源问题（`RESOURCE_LIMIT`，CLI 据此非零退出）。
pub fn assessment_refusal(assessment: &ResourceAssessment) -> Option<JpaError> {
    if assessment.admitted() {
        return None;
    }
    if let Some(from_budget) = assessment.budget.to_error() {
        return Some(error(from_budget, "assess"));
    }
    Some(
        error(
            JpaError::resource_exhausted(format!(
                "Heap Dump 申请量超会话额度：估算 {} 字节 > 会话磁盘额度 {} 字节（{}）",
                assessment.estimated_bytes,
                assessment.session_disk_bytes,
                assessment.numbers()
            )),
            "assess",
        )
        .with_diagnostic("estimated", assessment.estimated_bytes.to_string())
        .with_diagnostic("session_disk", assessment.session_disk_bytes.to_string()),
    )
}

/// 影响评估（JPA-03-007 §4.4「可能造成 STW/长暂停」+ 计划 §4.8）。
///
/// `may_pause_target` **恒为 `Some(true)`**：heap dump 的实现是安全点里遍历堆，
/// 写成 `None` 或 `false` 就是把高危操作读成低成本操作。
#[must_use]
pub fn impact_of_dump(
    request: &HeapDumpRequest,
    assessment: &ResourceAssessment,
    authorization: &HeapDumpAuthorization,
    observed_duration_ms: Option<u64>,
) -> TargetImpact {
    let mut notes = vec![format!(
        "Heap Dump 在安全点遍历堆：必然暂停目标（`-all` = {}），产物估算 {} 字节，依据「{}」；{}",
        request.flags.include_garbage,
        assessment.estimated_bytes,
        assessment.basis.label(),
        assessment.numbers()
    )];
    if let Some(detail) = assessment.budget.refusal() {
        notes.push(format!("预算判定：{detail}"));
    }
    if observed_duration_ms.is_none() {
        notes.push(
            "耗时未实测：`estimated_duration_ms` 留空而不是猜一个——堆大小与磁盘速度本机差异极大"
                .to_string(),
        );
    }
    TargetImpact {
        severity: if request.flags.include_garbage {
            ImpactSeverity::Severe
        } else {
            ImpactSeverity::High
        },
        may_pause_target: Some(true),
        affected_threads: request.thread_count,
        estimated_bytes: Some(assessment.estimated_bytes),
        estimated_duration_ms: observed_duration_ms,
        authorized_risk_tier: authorization.risk_tier.clone(),
        notes: Some(notes.join("；")),
    }
}

// ─────────────────────── 段 3：执行 ───────────────────────

/// 成功回显的形状（实测两臂不同，见模块头第 1 条）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EchoShape {
    /// JDK 21：`Dumping heap to <path> ...` + `Heap dump file created [N bytes in S secs]`
    TwoLineWithPathAndBytes,
    /// JDK 8u202：只有裸 `Heap dump file created`
    BareCreatedOnly,
}

impl EchoShape {
    /// 词表标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            EchoShape::TwoLineWithPathAndBytes => "TWO_LINE_WITH_PATH_AND_BYTES",
            EchoShape::BareCreatedOnly => "BARE_CREATED_ONLY",
        }
    }

    /// 该形状能否提供体积（只有 21 能）。
    #[must_use]
    pub const fn carries_size(self) -> bool {
        matches!(self, EchoShape::TwoLineWithPathAndBytes)
    }

    /// 从正文判形状（`Dumping heap to` 是 21 独有的一行）。
    #[must_use]
    pub fn of(body: &str) -> Option<Self> {
        if body.contains("Dumping heap to") {
            Some(EchoShape::TwoLineWithPathAndBytes)
        } else if body.contains("Heap dump file created") {
            Some(EchoShape::BareCreatedOnly)
        } else {
            None
        }
    }
}

/// rc=0 的失败类别（每条都对应实测的一行原文）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefusalKind {
    /// `File exists`（未带 `-overwrite`）
    FileExists,
    /// `No such file or directory`（父目录不存在）
    MissingDirectory,
    /// `The argument 'filename' is mandatory.`
    MissingArgument,
    /// `Unknown argument '<path>' in diagnostic command.`（8 臂不支持该标志）
    UnknownArgument {
        /// 被 JVM 当成未知参数的原文（**可能含路径**，进报告前必须脱敏）
        detail: String,
    },
    /// 其它 JVM 侧拒绝
    Other {
        /// 命中的判据针
        needle: &'static str,
        /// 正文首行
        detail: String,
    },
}

impl RefusalKind {
    /// 从判据针归类（`needle` 来自 [`crate::command`] 的分类结果）。
    #[must_use]
    pub fn from_needle(needle: &'static str, detail: &str) -> Self {
        match needle {
            "File exists" => RefusalKind::FileExists,
            "No such file or directory" => RefusalKind::MissingDirectory,
            "Unable to create" if detail.contains("No such file or directory") => {
                RefusalKind::MissingDirectory
            }
            "Unable to create" => RefusalKind::FileExists,
            "The argument 'filename' is mandatory" => RefusalKind::MissingArgument,
            "Unknown argument" => RefusalKind::UnknownArgument {
                detail: detail.to_string(),
            },
            other => RefusalKind::Other {
                needle: other,
                detail: detail.to_string(),
            },
        }
    }

    /// 人读结论。
    #[must_use]
    pub fn disclosure(&self) -> String {
        match self {
            RefusalKind::FileExists => {
                "目标路径已存在且未带 -overwrite（8 臂没有该标志，须先换路径）".to_string()
            }
            RefusalKind::MissingDirectory => "落点父目录不存在（JVM 不会代建目录）".to_string(),
            RefusalKind::MissingArgument => "缺 filename 位置参数".to_string(),
            RefusalKind::UnknownArgument { detail } => {
                format!("该臂不接受这条标志：{detail}（回显含路径，进报告前须脱敏）")
            }
            RefusalKind::Other { needle, detail } => {
                format!("JVM 侧拒绝（判据 {needle}）：{detail}")
            }
        }
    }
}

/// 一次 `GC.heap_dump` 回显的解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeapDumpEcho {
    /// 回显形状（`None` = 既无成功行也无 `Dumping heap to`，即失败或未知形态）
    pub shape: Option<EchoShape>,
    /// 21 臂回显里的落点（8 臂恒 `None`）
    pub echoed_path: Option<String>,
    /// 21 臂回显里的字节数（8 臂恒 `None`）
    pub declared_bytes: Option<u64>,
    /// `in 0.009 secs` 原文（实测两臂只有 21 有）
    pub elapsed_text: Option<String>,
    /// 判定为拒绝时的类别
    pub refusal: Option<RefusalKind>,
    /// 正文（脱敏前）
    pub body: String,
}

/// 解析 `GC.heap_dump` 正文。
///
/// 路径取 `Dumping heap to ` 之后、` ...` 之前的整段（实测该行的路径**不带引号**且可能含空格，
/// 所以不能按空白切 token）；体积取 `[N bytes in S secs]` 方括号里的 `N`。
#[must_use]
pub fn parse_heap_dump_body(body: &str) -> HeapDumpEcho {
    let echoed_path = body
        .lines()
        .find(|line| line.starts_with("Dumping heap to "))
        .map(|line| {
            let text = line.trim_start_matches("Dumping heap to ").trim_end();
            // 实测行末是 ` ...`（三个点，JVM 的「进行中」省略号）：只能剔后缀，
            // 不能 `trim_end_matches('.')`——那会把真以点开头的路径尾部也剔掉。
            text.strip_suffix("...")
                .unwrap_or(text)
                .trim_end()
                .to_string()
        });
    let declared_bytes = parse_created_bytes(body);
    let elapsed_text = parse_created_secs(body);
    HeapDumpEcho {
        shape: EchoShape::of(body),
        echoed_path,
        declared_bytes,
        elapsed_text,
        refusal: None,
        body: body.to_string(),
    }
}

/// 取 `Heap dump file created [4205500 bytes in 0.009 secs]` 里的字节数。
#[must_use]
pub fn parse_created_bytes(body: &str) -> Option<u64> {
    let (_, after) = body.rsplit_once("[")?;
    let (number, _) = after.split_once(" bytes")?;
    let digits: String = number.chars().filter(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u64>().ok()
}

/// 取同一方括号里的秒数文本（原样保留，不做单位换算——0.009 s 换成毫秒会把有效位抹掉）。
#[must_use]
pub fn parse_created_secs(body: &str) -> Option<String> {
    let (_, after) = body.rsplit_once(" in ")?;
    let (secs, _) = after.split_once(" secs")?;
    if secs.is_empty() || !secs.chars().all(|ch| ch.is_ascii_digit() || ch == '.') {
        return None;
    }
    Some(secs.to_string())
}

/// 臂能力表（哪些标志在该臂真被接受）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeapDumpArm {
    /// `-all` 是否在位（两臂实测都接受，故初值为 `Some(true)`而不是 `None`）
    pub supports_all: Option<bool>,
    /// `-overwrite` 是否在位
    pub supports_overwrite: Option<bool>,
    /// `-gz=<n>` 是否在位
    pub supports_gzip: Option<bool>,
    /// 成功回显形状（实测 8 臂没有字节行）
    pub echo_shape: Option<EchoShape>,
    /// 取证方法说明
    pub evidence: String,
}

impl Default for HeapDumpArm {
    fn default() -> Self {
        Self::unprobed()
    }
}

impl HeapDumpArm {
    /// 未探测态（`-overwrite`/`-gz` 一切按未知，见 [`HeapDumpArm::flag_state`]）。
    ///
    /// `-all` 是唯一的例外：POC-14 G 臂**两臂**都拿到了 `-all` 的成功产物
    /// （21 臂 5 081 685 B、 8 臂 7 970 229 B），故它是已验证在位而不是未探测。
    #[must_use]
    pub const fn unprobed() -> Self {
        Self {
            supports_all: Some(true),
            supports_overwrite: None,
            supports_gzip: None,
            echo_shape: None,
            evidence: String::new(),
        }
    }

    /// 某标志的在位状态（`None` = 未探测：调用方必须按不可用处理并披露，不得默认放行）。
    #[must_use]
    pub fn flag_state(&self, flag: DumpFlagKind) -> Option<bool> {
        match flag {
            DumpFlagKind::All => self.supports_all,
            DumpFlagKind::Overwrite => self.supports_overwrite,
            DumpFlagKind::Gzip => self.supports_gzip,
        }
    }

    /// 记一次成功（回显里有该标志 ⇒ 在位）。
    pub fn note_accepted(&mut self, flag: DumpFlagKind) {
        match flag {
            DumpFlagKind::All => self.supports_all = Some(true),
            DumpFlagKind::Overwrite => self.supports_overwrite = Some(true),
            DumpFlagKind::Gzip => self.supports_gzip = Some(true),
        }
    }

    /// 记一次臂差拒绝（`Unknown argument` 即命令级/参数级不支持）。
    pub fn note_rejected(&mut self, flag: DumpFlagKind) {
        match flag {
            DumpFlagKind::All => self.supports_all = Some(false),
            DumpFlagKind::Overwrite => self.supports_overwrite = Some(false),
            DumpFlagKind::Gzip => self.supports_gzip = Some(false),
        }
    }

    /// 未探测项的披露语句（无则 `None`）。
    #[must_use]
    pub fn unprobed_note(&self) -> Option<String> {
        let mut missing = Vec::new();
        if self.supports_overwrite.is_none() {
            missing.push("-overwrite");
        }
        if self.supports_gzip.is_none() {
            missing.push("-gz");
        }
        if missing.is_empty() {
            return None;
        }
        Some(format!(
            "{} 在本臂未探测：按不可用处理（**未探测 ≠ 支持**），需要时先做一次探测调用",
            missing.join(", ")
        ))
    }
}

/// 标志种类（臂表按种类而不是按具体值记，因为 `-gz=1` 与 `-gz=9` 的在位性是同一件事）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DumpFlagKind {
    /// `-all`
    All,
    /// `-overwrite`
    Overwrite,
    /// `-gz=<n>`
    Gzip,
}

/// 落点权限策略（模块头第 5 条：heap dump 的 `0600` 是**应当**，`0644` 是过宽）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DumpModePolicy {
    /// 仅属主可读写（0600 一类）
    OwnerOnly,
    /// 组内可读（0640/0644 一类）
    GroupReadable,
    /// 其他人可读（0644/0664/0666 一类）
    WorldReadable,
}

impl DumpModePolicy {
    /// 由权限位判档（其他位优先：`0604` 这种只给其他用户的形态不得被组位遮盖）。
    #[must_use]
    pub const fn from_mode(mode: u32) -> Self {
        if mode & 0o007 != 0 {
            DumpModePolicy::WorldReadable
        } else if mode & 0o070 != 0 {
            DumpModePolicy::GroupReadable
        } else {
            DumpModePolicy::OwnerOnly
        }
    }

    /// 人读结论：堆转储含明文口令与业务数据，只有 `0600` 一类可接受。
    ///
    /// `GroupReadable`（0640/0600+组读）也**不算**可接受：同一目录下的服务账号往往
    /// 就在组里，而 JPA-03-007 §4.5 要求的是产物只向分析者开放。实测两臂成功产物
    /// 都是 `0600`，即「更严」并不代价。
    #[must_use]
    pub const fn is_acceptable(self) -> bool {
        matches!(self, DumpModePolicy::OwnerOnly)
    }
}

/// 段 3 的产物：一次执行的完整记录。
#[derive(Debug, Clone, PartialEq)]
pub struct HeapDumpRun {
    /// 实际送出的语句（进报告时路径要脱敏）
    pub statement: String,
    /// 通道原始结果（rc/stdout/stderr/墙钟）
    pub reply: JcmdReply,
    /// 回显解析结果
    pub echo: HeapDumpEcho,
    /// 落点（以请求路径为准，实测两臂都写到该路径）
    pub path: PathBuf,
    /// 被臂表丢弃的标志（`-all` 不会被丢弃——它改变产物语义）
    pub dropped_flags: Vec<String>,
    /// 执行段披露
    pub disclosures: Vec<String>,
}

impl HeapDumpRun {
    /// 是否成功（判据是 [`JcmdOutcome`]，不是退出码——实测两类失败都 rc=0）。
    #[must_use]
    pub fn succeeded(&self) -> bool {
        self.echo.refusal.is_none() && self.outcome().is_success()
    }

    /// 通道判定结论。
    #[must_use]
    pub fn outcome(&self) -> JcmdOutcome {
        self.reply.outcome()
    }

    /// 实测墙钟毫秒（进影响评估的 `estimated_duration_ms` 位，作为**已观测**值）。
    #[must_use]
    pub const fn wall_ms(&self) -> u64 {
        self.reply.elapsed_ms
    }
}

/// 段 3 执行器（通道由组合根注入：heap dump 与 JFR 走的是**同一条** `jcmd` 通道，
/// 差异只是超时档位，而超时是通道实现内部按语句选的）。
#[derive(Debug)]
pub struct HeapDumpExecutor<T> {
    transport: T,
    pid: u32,
    arm: HeapDumpArm,
}

impl<T: RecordingTransport> HeapDumpExecutor<T> {
    /// 以 pid 与臂表构造。
    #[must_use]
    pub fn new(transport: T, pid: u32, arm: HeapDumpArm) -> Self {
        Self {
            transport,
            pid,
            arm,
        }
    }

    /// 当前臂表。
    #[must_use]
    pub fn arm(&self) -> &HeapDumpArm {
        &self.arm
    }

    /// 借出通道（段 3 与 [`crate::recording::RecordingController`] 共用的就是**同一条**
    /// `jcmd` 通道：组合根需要能拿到它以便复用与统计发包量）。
    #[must_use]
    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// 组装语句（不发包，供门禁与测试直接打）。
    ///
    /// 丢弃规则见模块纪律第 2 条：`-all` 不可丢弃（改变产物内容），`-overwrite`/`-gz`
    /// 可按臂丢弃但必须进 `disclosed` 出参；而**未探测**时按不可用处理，同样丢弃并披露。
    pub fn build_statement(
        &self,
        request: &HeapDumpRequest,
        disclosed: &mut Vec<String>,
    ) -> Result<String, JpaError> {
        let mut tokens = Vec::new();
        if request.flags.include_garbage {
            match self.arm.flag_state(DumpFlagKind::All) {
                Some(false) => {
                    return Err(error(
                        JpaError::unsupported_version(
                            "本臂不支持 -all：丢弃它等于给用户一个**内容不同**的产物，宁可拒",
                        ),
                        "build_statement",
                    ))
                }
                _ => tokens.push("-all".to_string()),
            }
        }
        if request.flags.overwrite {
            match self.arm.flag_state(DumpFlagKind::Overwrite) {
                Some(true) => tokens.push("-overwrite".to_string()),
                state => {
                    disclosed.push(format!(
                        "-overwrite 已按臂丢弃（{}）：若目标路径已存在，本次执行会以 rc=0 的 \
                         `File exists` 失败，**不会覆盖旧产物**（旧产物不是本次的产物）",
                        if state == Some(false) {
                            "实测不支持"
                        } else {
                            "未探测"
                        }
                    ));
                }
            }
        }
        if let Some(level) = request.flags.compression {
            match self.arm.flag_state(DumpFlagKind::Gzip) {
                Some(true) => tokens.push(format!("-gz={level}")),
                state => disclosed.push(format!(
                    "-gz={level} 已按臂丢弃（{}）：产物将是未压缩形态，体积与耗时按未压缩预期",
                    if state == Some(false) {
                        "实测不支持"
                    } else {
                        "未探测"
                    }
                )),
            }
        }
        let flags: Vec<&str> = tokens.iter().map(String::as_str).collect();
        quote_positional("GC.heap_dump", &flags, &request.path.to_string_lossy())
    }

    /// 段 3：发一条 `GC.heap_dump` 并解析回显。
    ///
    /// 调用方必须先过段 1（[`HeapDumpAuthorization::check`]）与段 2
    /// （[`assess`] + [`assessment_refusal`]）——本函数**不**重复校验授权，那是组合根的
    /// 编排职责；但它拒绝在评估未通过时执行（见 `assessment` 参数上的 `admitted()` 判定），
    /// 因为「四段缺一不可」在本 crate 里必须有一处能被用例钉住。
    pub fn execute(
        &mut self,
        request: &HeapDumpRequest,
        assessment: &ResourceAssessment,
    ) -> Result<HeapDumpRun, JpaError> {
        if !assessment.admitted() {
            return Err(error(
                JpaError::resource_exhausted(format!(
                    "资源评估未通过即发起执行（四段缺一不可）：{}",
                    assessment.numbers()
                )),
                "execute",
            ));
        }
        let mut disclosures = Vec::new();
        let statement = self.build_statement(request, &mut disclosures)?;
        if let Some(note) = self.arm.unprobed_note() {
            disclosures.push(note);
        }
        let reply = self.transport.run(self.pid, &statement)?;
        let outcome = reply.outcome();
        let body = reply.body().to_string();
        let mut echo = parse_heap_dump_body(&body);
        match &outcome {
            JcmdOutcome::Executed => {
                if let Some(shape) = echo.shape {
                    // 只有真正出现成功行才更新臂表：rc=0 的失败文本里也可能带 `Dumping heap to`
                    // 带体积的形状（21 臂）可以覆盖先前记下的裸形态；反之不覆盖。
                    if shape.carries_size() || self.arm.echo_shape.is_none() {
                        self.arm.echo_shape = Some(shape);
                    }
                    // 只有**真的把标志送出去**且成功，才能记「该臂接受」：未探测时
                    // build_statement 会把标志丢弃，此时成功回显只证明不带标志能成。
                    if statement_has_flag(&statement, "-overwrite")
                        && self.arm.supports_overwrite.is_none()
                    {
                        self.arm.note_accepted(DumpFlagKind::Overwrite);
                    }
                    if statement_has_flag(&statement, "-gz=") && self.arm.supports_gzip.is_none() {
                        self.arm.note_accepted(DumpFlagKind::Gzip);
                    }
                } else {
                    disclosures.push(format!(
                        "回显既无 `Heap dump file created` 也无 `Dumping heap to`：判为成功但形态未知。正文：{body}"
                    ));
                }
            }
            JcmdOutcome::Rejected { needle, .. } => {
                // 传**全文**而不是 JcmdOutcome 里的 `detail`（那只是正文首行）：实测 21 臂的
                // 失败回显首行是 `Dumping heap to <path> ...`，拒绝原因在第二行，按首行归类
                // 会把「目录不存在」读成「文件已存在」——两者的处置建议完全相反。
                let refusal = RefusalKind::from_needle(needle, &body);
                if matches!(refusal, RefusalKind::UnknownArgument { .. }) {
                    if statement_has_flag(&statement, "-overwrite") {
                        self.arm.note_rejected(DumpFlagKind::Overwrite);
                    }
                    if statement_has_flag(&statement, "-gz=") {
                        self.arm.note_rejected(DumpFlagKind::Gzip);
                    }
                }
                echo.refusal = Some(refusal);
            }
            other => {
                echo.refusal = Some(RefusalKind::Other {
                    needle: "",
                    detail: format!("{other:?}"),
                });
            }
        }
        if echo.declared_bytes.is_none() && echo.shape == Some(EchoShape::BareCreatedOnly) {
            disclosures.push(
                "该臂回显不含字节数（实测 8u202 只回裸 `Heap dump file created`）：体积以 stat 为唯一来源"
                    .to_string(),
            );
        }
        disclosures.push(format!(
            "退出码 {}（rc=0 **不等于**操作成功，判据是文本针表）",
            reply.exit_code.map_or_else(
                || "未取到（本端超时杀掉）：目标侧可能仍在写文件，超时**不会**取消 JVM 的 dump"
                    .to_string(),
                |code| code.to_string()
            )
        ));
        Ok(HeapDumpRun {
            statement,
            reply,
            echo,
            path: request.path.clone(),
            dropped_flags: disclosures
                .iter()
                .filter(|note| note.contains("已按臂丢弃"))
                .cloned()
                .collect(),
            disclosures,
        })
    }
}

// ─────────────────────── 段 4：登记 ───────────────────────

/// 判代际与编码所需的最小头部字节数。
///
/// 为什么不是 16：POC-14 G 臂实测两臂产物的 `head16` 都是
/// `4a415641 2050524f 46494c45 20312e30` = `JAVA PROFILE 1.0`——版本末位数字（1/2）
/// 落在第 19~20 字节，**只取 16 字节永远分不出 1.0.1 与 1.0.2**。取 32 字节既能覆盖
/// null 结尾的标题串（19 字节）也能覆盖后面的 identifier size（8 字节）。
pub const HPROF_HEAD_BYTES: usize = 32;

/// HPROF 版本头（实测两臂不同）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HprofVersion {
    /// JDK 8u202 实测
    V1_0_1,
    /// JDK 21 实测
    V1_0_2,
}

impl HprofVersion {
    /// 全部取值。
    pub const ALL: [HprofVersion; 2] = [HprofVersion::V1_0_1, HprofVersion::V1_0_2];

    /// 版本标签（与文件头字符串一致）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            HprofVersion::V1_0_1 => "JAVA PROFILE 1.0.1",
            HprofVersion::V1_0_2 => "JAVA PROFILE 1.0.2",
        }
    }

    /// 从头部字节判版本。
    ///
    /// **必须先截到第一个 NUL**：实测标题串是 null 结尾（19 字节），其后是 tag 与
    /// identifier size 等**二进制**（G 臂两臂都含 0xa2/0xaf 这类非 UTF-8 起始字节），
    /// 直接对整段 32 字节做 `from_utf8` 会整体失败——版本字段自此恒为「未识别」。
    #[must_use]
    pub fn from_head(head: &[u8]) -> Option<Self> {
        let title = match head.iter().position(|byte| *byte == 0) {
            Some(at) => &head[..at],
            None => head,
        };
        let text = std::str::from_utf8(title).ok()?;
        Self::ALL
            .into_iter()
            .find(|version| text.starts_with(version.label()))
    }

    /// 披露：版本号是 `parser-hprof` 的分支依据，本 crate 不判兼容性。
    #[must_use]
    pub const fn disclosure(self) -> &'static str {
        match self {
            HprofVersion::V1_0_1 => {
                "1.0.1（JDK 8 实测）：由 parser-hprof 按版本分支，本层不判兼容性"
            }
            HprofVersion::V1_0_2 => {
                "1.0.2（JDK 21 实测）：由 parser-hprof 按版本分支，本层不判兼容性"
            }
        }
    }
}

/// 产物实际编码（**只看魔数**，不看扩展名——模块头第 7 条）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactEncoding {
    /// 明文 HPROF
    PlainHprof,
    /// gzip（`-gz=<n>` 的产物，扩展名仍是 `.hprof`）
    Gzip,
}

impl ArtifactEncoding {
    /// gzip 魔数（实测 `1f 8b 08 10 …`）。
    pub const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

    /// 从头部字节判编码。
    #[must_use]
    pub fn from_head(head: &[u8]) -> Option<Self> {
        if head.len() >= 2 && head[..2] == Self::GZIP_MAGIC {
            return Some(ArtifactEncoding::Gzip);
        }
        if HprofVersion::from_head(head).is_some() {
            return Some(ArtifactEncoding::PlainHprof);
        }
        None
    }

    /// `parser-hprof` 能否直接读（gzip 需先解压 ⇒ 本层把它判为「不可直接读」）。
    #[must_use]
    pub const fn is_directly_readable(self) -> bool {
        matches!(self, ArtifactEncoding::PlainHprof)
    }
}

/// 体积来源（实测 8 臂回显无字节数，见模块头第 1 条）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeSource {
    /// 回显 `[N bytes …]` 与 `stat` 一致
    EchoAndStat,
    /// 只有 `stat`（该臂回显不给体积）
    StatOnly,
    /// 回显与 `stat` 不符（以 `stat` 为登记值，差值进披露）
    Conflicted,
    /// 产物不存在（回显成功但没有文件）
    Absent,
}

impl SizeSource {
    /// 人读结论。
    #[must_use]
    pub const fn disclosure(self) -> &'static str {
        match self {
            SizeSource::EchoAndStat => "回显体积与 stat 一致",
            SizeSource::StatOnly => "该臂回显不含字节数，体积取 stat（唯一来源）",
            SizeSource::Conflicted => "回显与 stat 不符，登记值取 stat 并披露差值",
            SizeSource::Absent => "回显声称已创建但文件不存在",
        }
    }
}

/// 来源环境（JPA-03-007 §4.5「登记写来源环境」；路径类字段一律只存标签，见 disclosures）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceEnvironment {
    /// 目标 pid
    pub pid: u32,
    /// `java -version` 首行（脱敏后原样存）
    pub jvm_version: Option<String>,
    /// JAVA_HOME 的 **basename**（全路径含用户名，不入登记）
    pub java_home_label: Option<String>,
    /// 操作系统标签
    pub os_label: Option<String>,
    /// 架构标签
    pub arch_label: Option<String>,
}

impl SourceEnvironment {
    /// 字段缺项的披露（缺项要能说清是「没采」还是「采不到」）。
    #[must_use]
    pub fn disclosures(&self) -> Vec<String> {
        let mut notes = Vec::new();
        if self.jvm_version.is_none() {
            notes.push("来源环境缺 JVM 版本：HPROF 版本与 JDK 版本的对应无法回查".to_string());
        }
        if self.java_home_label.is_none() {
            notes.push("来源环境缺 JAVA_HOME 标签（只存 basename，全路径含用户名）".to_string());
        }
        notes
    }
}

/// 段 4 的产物登记记录。
#[derive(Debug, Clone, PartialEq)]
pub struct HeapDumpArtifact {
    /// 落盘路径（本地持有；进报告时脱敏）
    pub path: PathBuf,
    /// 登记体积（stat 为准）
    pub size_bytes: Option<u64>,
    /// 体积来源判定
    pub size_source: SizeSource,
    /// 回显体积（21 臂才有）
    pub declared_bytes: Option<u64>,
    /// sha256 十六进制（由上层注入——本 crate 不带摘要算法依赖）
    pub sha256: Option<String>,
    /// 权限位判定
    pub permissions: Option<ArtifactPermissions>,
    /// HPROF 版本
    pub version: Option<HprofVersion>,
    /// 实际编码
    pub encoding: Option<ArtifactEncoding>,
    /// 取到的头部字节数（判「读得不够长」与「内容不符」两种情形的唯一依据）
    pub head_len: usize,
    /// 本次语句实际送出时是否带 `-all`（按语句 token 判定，不按请求标志）
    ///
    /// 登记的必须是**真正送出的那条命令**的产物：G 臂实测同一目标默认 dump
    /// 4206297 字节、`-all` 5081685 字节，两份文件内容口径不同（后者含不可达对象）。
    /// 若按请求标志回填，`-all` 被臂表丢弃时也会记成「含垃圾对象」，下游支配树会把
    /// 不可达对象算进 retained size。
    pub included_garbage: bool,
    /// 来源环境
    pub source_environment: SourceEnvironment,
    /// 登记时刻
    pub registered_at: Timestamp,
    /// 影响记录（段 2/3 的产物，必须随登记一起走，否则事后无法回查当时的停顿预期）
    pub impact: TargetImpact,
}

/// 段 4 的输入（由调用方在 dump 之后实测：`stat` + `sha256` + 头 16 字节）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeapDumpObservation {
    /// `stat` 得到的字节数（`None` = 文件不存在）
    pub size_bytes: Option<u64>,
    /// 权限模式（低 9 位）
    pub mode: Option<u32>,
    /// 头部字节（至少 [`HPROF_HEAD_BYTES`] 字节；用于判 HPROF 版本与 gzip）
    pub head: Vec<u8>,
    /// sha256（上层算，本 crate 不引摘要依赖）
    pub sha256: Option<String>,
}

/// 段 4：把执行结果与实测登记成产物。
///
/// 三处「不猜」：
/// - 体积以 `stat` 为准，回显只做交叉核对（8 臂回显根本没有体积）；
/// - 回显成功但文件不存在 ⇒ 判 [`SizeSource::Absent`] 并**拒**（登记一个不存在的产物
///   会让 `parser-hprof` 报一个查不到根因的错）；
/// - 无 sha256 只披露不伪造（`ArtifactRef::sha256` 允许 `None`，但报告必须点名）。
pub fn register(
    run: &HeapDumpRun,
    observation: &HeapDumpObservation,
    source_environment: SourceEnvironment,
    impact: TargetImpact,
) -> Result<HeapDumpArtifact, JpaError> {
    let declared_bytes = run.echo.declared_bytes;
    let size_source = match (observation.size_bytes, declared_bytes) {
        (None, _) => SizeSource::Absent,
        (Some(actual), Some(declared)) if actual != declared => SizeSource::Conflicted,
        (Some(_), Some(_)) => SizeSource::EchoAndStat,
        (Some(_), None) => SizeSource::StatOnly,
    };
    if size_source == SizeSource::Absent {
        return Err(error(
            JpaError::storage_failure(format!(
                "GC.heap_dump 回显未报错但产物不存在：{}（登记段拒绝登记空产物）",
                run.path.display()
            )),
            "register",
        )
        .with_diagnostic("statement", run.statement.clone()));
    }
    let version = HprofVersion::from_head(&observation.head);
    let encoding = ArtifactEncoding::from_head(&observation.head);
    Ok(HeapDumpArtifact {
        path: run.path.clone(),
        size_bytes: observation.size_bytes,
        size_source,
        declared_bytes,
        sha256: observation.sha256.clone(),
        permissions: observation.mode.map(ArtifactPermissions::from_mode),
        version,
        encoding,
        head_len: observation.head.len(),
        included_garbage: statement_has_flag(&run.statement, "-all"),
        source_environment,
        registered_at: Timestamp::now(),
        impact,
    })
}

impl HeapDumpArtifact {
    /// 交给 `contract::ArtifactRef` 的形态（组合根据此写 `raw_artifact`）。
    #[must_use]
    pub fn to_artifact(&self) -> ArtifactRef {
        ArtifactRef {
            kind: ArtifactKind::HeapDump,
            path: self.path.clone(),
            size: self.size_bytes.map(DataSize::from_bytes),
            sha256: self.sha256.clone(),
        }
    }

    /// `raw_artifact` 行的字段载体（本 crate 不碰 storage，见模块头）。
    #[must_use]
    pub fn raw_artifact_fields(&self) -> RawArtifactFields {
        RawArtifactFields {
            kind_label: "hprof".to_string(),
            path: self.path.clone(),
            size_bytes: self.size_bytes,
            sha256: self.sha256.clone(),
            encoding_label: self.encoding.map_or_else(
                || "UNKNOWN".to_string(),
                |encoding| encoding_label(encoding).to_string(),
            ),
            hprof_version_label: self
                .version
                .map_or_else(|| "UNKNOWN", HprofVersion::label)
                .to_string(),
            notes: self.disclosures(),
        }
    }

    /// 登记段披露（每条都是「读者不看代码也能明白当时判定依据」的层次）。
    #[must_use]
    pub fn disclosures(&self) -> Vec<String> {
        let mut notes = vec![format!("体积来源：{}", self.size_source.disclosure())];
        if let (Some(actual), Some(declared)) = (self.size_bytes, self.declared_bytes) {
            if actual != declared {
                notes.push(format!(
                    "回显体积 {declared} 与实测 {actual} 不符（差 {}），登记值取实测",
                    actual.abs_diff(declared)
                ));
            }
        }
        if self.sha256.is_none() {
            notes.push(
                "Heap Dump 未登记 sha256：本 crate 不带摘要算法（由上层注入），完整性未验证"
                    .to_string(),
            );
        }
        if let Some(permissions) = &self.permissions {
            let policy = DumpModePolicy::from_mode(permissions.mode & 0o777);
            if !policy.is_acceptable() {
                notes.push(format!(
                    "产物权限 {} 宽于 0600（实测两臂成功产物均为 0600）：堆转储含明文口令与业务数据，\
                     须收紧或在报告里点名",
                    permissions.octal()
                ));
            }
        } else {
            notes.push("产物权限未取到（stat 失败或路径不可读）：不能默认它是 0600".to_string());
        }
        match self.encoding {
            Some(ArtifactEncoding::Gzip) => notes.push(
                "产物实际是 gzip（扩展名仍是 .hprof）：parser-hprof 不能直接读，须先解压或改走解压入口"
                    .to_string(),
            ),
            Some(ArtifactEncoding::PlainHprof) => {
                if let Some(version) = self.version {
                    notes.push(format!("HPROF 版本 {}", version.label()));
                }
            }
            None => {
                if self.head_len < HPROF_HEAD_BYTES {
                    notes.push(format!(
                        "只取到 {} 字节头部（判代际需 ≥ {HPROF_HEAD_BYTES} 字节）：既不能确认也不能否认 HPROF，不得当作可读产物交接",
                        self.head_len
                    ));
                } else {
                    notes.push(
                        "产物头既不是 HPROF 也不是 gzip：扩展名与内容不符，不得按 HPROF 交解析"
                            .to_string(),
                    );
                }
            },
        }
        notes.extend(self.source_environment.disclosures());
        notes
    }

    /// 交 `parser-hprof` 的交接说明（与 [`crate::recording::ChunkTable::handoff_notes`] 同角色）。
    #[must_use]
    pub fn handoff_notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        notes.push(format!(
            "交接 parser-hprof：{}，{}",
            self.version.map_or_else(
                || "版本头未识别".to_string(),
                |version| version.label().to_string()
            ),
            self.size_source.disclosure()
        ));
        if let Some(encoding) = self.encoding {
            if !encoding.is_directly_readable() {
                notes.push("本产物需先解压（编码 gzip），直接按 HPROF 打开必然失败".to_string());
            }
        }
        if !self.impact.is_evaluated() {
            notes.push(
                "影响评估未落定（severity=UNKNOWN 或停顿判定缺失）：报告里不得把本次 dump 读成低成本操作"
                    .to_string(),
            );
        }
        if self.included_garbage {
            notes.push(
                "本次 dump 带 `-all`：堆内保留了不可达对象，支配树/retained size 与泄漏结论须按此口径读，\
                 不能与不带 `-all` 的历史产物直接对比体积"
                    .to_string(),
            );
        }
        notes
    }
}

/// 编码标签（`raw_artifact.encoding` 一列的词表）。
#[must_use]
pub const fn encoding_label(encoding: ArtifactEncoding) -> &'static str {
    match encoding {
        ArtifactEncoding::PlainHprof => "HPROF",
        ArtifactEncoding::Gzip => "GZIP",
    }
}

/// `raw_artifact` 行的字段载体（组合根写入用；本 crate 不依赖 storage）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawArtifactFields {
    /// 产物种类标签（`hprof`）
    pub kind_label: String,
    /// 路径（写库前须脱敏）
    pub path: PathBuf,
    /// 字节数
    pub size_bytes: Option<u64>,
    /// sha256
    pub sha256: Option<String>,
    /// 编码标签
    pub encoding_label: String,
    /// HPROF 版本标签
    pub hprof_version_label: String,
    /// 登记段披露（进 `notes` 一列，事后回查用）
    pub notes: Vec<String>,
}

/// 四段的顺序校验（给组合根与用例直接打）：任何一段缺失都在**这里**报出，
/// 而不是等某一段悄悄拿到 `Default` 值继续跑。
#[must_use]
pub fn missing_segments(
    authorization: Option<&HeapDumpAuthorization>,
    assessment: Option<&ResourceAssessment>,
    run: Option<&HeapDumpRun>,
    artifact: Option<&HeapDumpArtifact>,
) -> Vec<&'static str> {
    let mut missing = Vec::new();
    if authorization.is_none() {
        missing.push("授权");
    }
    if assessment.is_none() {
        missing.push("资源评估");
    }
    if run.is_none() {
        missing.push("执行");
    }
    if artifact.is_none() {
        missing.push("登记");
    }
    missing
}

/// 语句里是否真的带了某个标志（`execute` 回填臂表用）。
///
/// 为什么不看 `request.flags`：未探测的标志会被 [`HeapDumpExecutor::build_statement`] 丢弃，
/// 按请求判定就会把「我们根本没发」记成「该臂接受」——臂表自此永久误判为支持。
#[must_use]
fn statement_has_flag(statement: &str, flag: &str) -> bool {
    // 叫 `-gz=` 也得能命中 `-gz=1`：剔掉尾部 `=` 后按「整 token 相等或带 `=` 前缀」判，
    // 而不是子串包含——路径里完全可能出现 `-all` 这样的目录名。
    let stem = flag.trim_end_matches('=');
    statement
        .split_whitespace()
        .any(|token| token == stem || token.starts_with(&format!("{stem}=")))
}

#[cfg(test)]
mod tests;
