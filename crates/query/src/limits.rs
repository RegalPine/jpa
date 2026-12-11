//! §12.5 六项查询限制与取消能力（WP-P2-011）。
//!
//! ## 为什么限制要自成一层而不是写进 SQL
//!
//! `LIMIT ?` 只能约束「最大返回记录数」这一项。剩下五项——扫描量、执行时间、
//! 内存、并发、取消——都不是 SQL 能表达的：一条 `SELECT … WHERE json_col LIKE …`
//! 可以在 `LIMIT` 生效之前先把三百万行解完。所以本层做的是**预算核算**：
//! 每取一批数据之后更新用量，任一维度越界就地停止并返回 [`LimitHit`]。
//!
//! ## 「不卡死」是这一层的唯一硬指标
//!
//! JPA-07-005 §12.5 的原话是「查询超过资源预算时，应返回明确的限制状态，而不是
//! 导致整个应用卡死」。落到实现上有三个具体禁令：
//!
//! 1. 并发**不允许排队**。`Semaphore::acquire().await` 式的语义在预算打满时就是
//!    卡死，因此这里只有 `try_acquire`，抢不到立即返回 [`LimitKind::Concurrency`]；
//! 2. 内存必须**实测**。取 `jpa_kernel::procres` 的真实 RSS，而不是数「取回了
//!    多少行 × 猜测的行宽」——后者给出的通过结论是假的；测不到就返回
//!    [`MemoryCheck::Unverified`] 声明「这一项没执行」，不得当作通过；
//! 3. 取消必须是**协作式且按批检查**的。已经在内核里的 SQLite 调用无法中途
//!    打断，因此取消粒度 = 批大小；这也是 §12.4 要求流式分批的另一个理由。

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use jpa_kernel::JpaError;

/// 默认最大返回记录数（§12.5 第 1 项）。
pub const DEFAULT_MAX_RECORDS: u64 = 50_000;
/// 默认最大扫描数据量：256 MiB（§12.5 第 2 项）。
pub const DEFAULT_MAX_SCANNED_BYTES: u64 = 256 * 1024 * 1024;
/// 默认最大执行时间：10 秒（§12.5 第 3 项）。
pub const DEFAULT_MAX_DURATION_MS: u64 = 10_000;
/// 默认最大内存增量预算：64 MiB（§12.5 第 4 项）。
///
/// 这是**查询自身引起的增量**而不是进程总 RSS 上限：分析进程本身可能常驻几百 MB，
/// 拿进程 RSS 当阈值会让任何查询一上手就超限。
pub const DEFAULT_MAX_MEMORY_BYTES: u64 = 64 * 1024 * 1024;
/// 默认最大并发查询数（§12.5 第 5 项）。
pub const DEFAULT_MAX_CONCURRENCY: u32 = 4;

/// 被触发的限制维度（§12.5 六项，逐项可命名）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LimitKind {
    /// 最大返回记录数
    Records,
    /// 最大扫描数据量
    ScannedBytes,
    /// 最大执行时间
    Elapsed,
    /// 最大内存使用
    Memory,
    /// 最大并发数
    Concurrency,
    /// 取消能力（§12.5 第 6 项）
    Cancelled,
}

impl LimitKind {
    /// §12.5 列出的全部六项，顺序与规范原文一致。
    pub const ALL: [LimitKind; 6] = [
        LimitKind::Records,
        LimitKind::ScannedBytes,
        LimitKind::Elapsed,
        LimitKind::Memory,
        LimitKind::Concurrency,
        LimitKind::Cancelled,
    ];

    /// 规范原文标签（进报告与错误信息，不做本地化以免断言漂移）。
    pub const fn label(self) -> &'static str {
        match self {
            LimitKind::Records => "MAX_RECORDS",
            LimitKind::ScannedBytes => "MAX_SCANNED_BYTES",
            LimitKind::Elapsed => "MAX_DURATION",
            LimitKind::Memory => "MAX_MEMORY",
            LimitKind::Concurrency => "MAX_CONCURRENCY",
            LimitKind::Cancelled => "CANCELLED",
        }
    }

    /// 是否为「资源不够」而不是「用户不要了」。
    ///
    /// 二者必须分开：前者要在报告里声明数据不全（§12.5），后者是正常控制流，
    /// 把它算成一次资源超限会让取消看起来像故障。
    pub const fn is_resource_limit(self) -> bool {
        !matches!(self, LimitKind::Cancelled)
    }
}

/// 一次限制命中的完整现场。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitHit {
    /// 命中的维度
    pub kind: LimitKind,
    /// 命中时已经用掉的量
    pub used: u64,
    /// 允许的预算
    pub allowed: u64,
    /// 人读说明（会进 `Limited` 状态与报告）
    pub detail: String,
}

impl LimitHit {
    /// 构造一次命中。
    #[must_use]
    pub fn new(kind: LimitKind, used: u64, allowed: u64) -> Self {
        Self {
            kind,
            used,
            allowed,
            detail: format!("{} 超限：已用 {used}，预算 {allowed}", kind.label()),
        }
    }

    /// 该维度是否为资源限制（转 [`LimitKind::is_resource_limit`]）。
    #[must_use]
    pub const fn is_resource_limit(&self) -> bool {
        self.kind.is_resource_limit()
    }

    /// 升级成硬错误（供「调用方要求超限即失败而不是返回部分结果」的路径使用）。
    ///
    /// 错误码按维度分派：取消用 `CANCELLED`、超时用 `TIMEOUT`、其余用
    /// `RESOURCE_EXHAUSTED`。统一成一个会让 CLI 对「用户主动取消」也报资源不足。
    pub fn into_error(self, operation: &str) -> JpaError {
        let kind = self.kind;
        let error = match kind {
            LimitKind::Cancelled => JpaError::cancelled(self.detail),
            LimitKind::Elapsed => JpaError::timeout(self.detail),
            _ => JpaError::resource_exhausted(self.detail),
        };
        error
            .with_operation(format!("query.{operation}"))
            .with_module("jpa-query")
            .with_diagnostic("limit_kind", kind.label())
            .with_diagnostic("limit_used", self.used.to_string())
            .with_diagnostic("limit_allowed", self.allowed.to_string())
    }
}

/// 取消令牌：`Clone` 后各处共享同一份状态。
///
/// 刻意不做成「一次性消费」：同一个令牌可能同时被批次循环、并发许可与上层
/// 超时任务观察，任何一处消费都会让别处误判为未取消。
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// 新建未取消的令牌。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 发出取消请求。可重复调用。
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// 当前是否已请求取消。
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// 已取消则返回命中现场，供批次循环用 `?` 直接短路。
    pub fn check(&self) -> Result<(), LimitHit> {
        if self.is_cancelled() {
            Err(LimitHit::new(LimitKind::Cancelled, 1, 0))
        } else {
            Ok(())
        }
    }
}

/// 单次查询的内存实测结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryReading {
    /// 实测成功，附带来源标识（进证据链，§12.5 的通过结论必须可复核）
    Measured {
        /// 保守口径的常驻字节
        bytes: u64,
        /// 探针来源
        source: &'static str,
    },
    /// 本平台没有该探测能力
    Unavailable {
        /// 失败原因
        reason: String,
    },
}

impl MemoryReading {
    /// 是否拿到了可比较的数值。
    #[must_use]
    pub const fn is_measured(&self) -> bool {
        matches!(self, MemoryReading::Measured { .. })
    }

    /// 取字节数，未实测为 `None`。
    #[must_use]
    pub const fn bytes(&self) -> Option<u64> {
        match self {
            MemoryReading::Measured { bytes, .. } => Some(*bytes),
            MemoryReading::Unavailable { .. } => None,
        }
    }
}

/// 内存限制的检查结论——三态而不是布尔。
///
/// 布尔会把「测不到」混进「没超」，等于凭空造出一条没有依据的通过记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryCheck {
    /// 已实测且在预算内
    Within(MemoryReading),
    /// 已实测且超出预算（同时给出命中现场）
    Exceeded {
        /// 命中现场
        hit: LimitHit,
        /// 实测值
        reading: MemoryReading,
    },
    /// 无法实测：该限制**没有被执行**，必须对外声明
    Unverified {
        /// 原因（来自探针的错误）
        reason: String,
    },
}

impl MemoryCheck {
    /// 是否可用作「内存预算内」的证据。
    #[must_use]
    pub const fn is_within(&self) -> bool {
        matches!(self, MemoryCheck::Within(_))
    }
}

/// 六项限制的配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryLimits {
    /// 最大返回记录数
    pub max_records: u64,
    /// 最大扫描数据量（字节）
    pub max_scanned_bytes: u64,
    /// 最大执行时间（毫秒）
    pub max_duration_ms: u64,
    /// 最大内存增量（字节）
    pub max_memory_bytes: u64,
    /// 最大并发查询数
    pub max_concurrency: u32,
}

impl Default for QueryLimits {
    fn default() -> Self {
        Self {
            max_records: DEFAULT_MAX_RECORDS,
            max_scanned_bytes: DEFAULT_MAX_SCANNED_BYTES,
            max_duration_ms: DEFAULT_MAX_DURATION_MS,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
            max_concurrency: DEFAULT_MAX_CONCURRENCY,
        }
    }
}

impl QueryLimits {
    /// 零值预算：用于「任何一条限制都不许放宽」的自检（`tests/limits.rs` 依赖它
    /// 构造必然超限的场景）。
    #[must_use]
    pub const fn zeroed() -> Self {
        Self {
            max_records: 0,
            max_scanned_bytes: 0,
            max_duration_ms: 0,
            max_memory_bytes: 0,
            max_concurrency: 1,
        }
    }

    /// 校验配置本身。
    ///
    /// `max_concurrency = 0` 会让每一次查询都在 admission 处被拒，看起来像
    /// 「存储坏了」；这属于配置错误，必须在入口就拒绝而不是留到运行时。
    pub fn validate(&self) -> Result<(), JpaError> {
        if self.max_concurrency == 0 {
            return Err(JpaError::invalid_input(
                "max_concurrency 不能为 0：那会让任何查询都无法进入",
            )
            .with_operation("query.limits.validate")
            .with_module("jpa-query"));
        }
        if self.max_duration_ms == 0 {
            return Err(JpaError::invalid_input(
                "max_duration_ms 不能为 0：那等价于「立即取消」，请改用 CancelToken",
            )
            .with_operation("query.limits.validate")
            .with_module("jpa-query"));
        }
        Ok(())
    }

    /// 预算项数（§12.5 要求六项齐备，基数由 `tests/limits.rs` 锁定）。
    ///
    /// 第六项「取消能力」由 [`CancelToken`] 承担，不在这份数值清单里，因此这里
    /// 返回 5 并让调用方把两者相加——不伪装成六项数值预算。
    #[must_use]
    pub const fn numeric_limit_count(&self) -> usize {
        5
    }
}

/// 并发额度。共享一份，克隆体之间互斥。
#[derive(Debug)]
pub struct ConcurrencyBudget {
    active: AtomicU32,
    max: u32,
    /// 历史峰值并发；用于证明「限制确实起作用」而不是恰好没并发
    peak: AtomicU32,
    /// 被拒次数
    rejected: AtomicU64,
}

impl ConcurrencyBudget {
    /// 按预算上限构造。
    #[must_use]
    pub fn new(max: u32) -> Self {
        Self {
            active: AtomicU32::new(0),
            max,
            peak: AtomicU32::new(0),
            rejected: AtomicU64::new(0),
        }
    }

    /// 从配置构造。
    #[must_use]
    pub fn from_limits(limits: &QueryLimits) -> Self {
        Self::new(limits.max_concurrency)
    }

    /// 预算上限。
    #[must_use]
    pub const fn max(&self) -> u32 {
        self.max
    }

    /// 当前在跑的查询数。
    #[must_use]
    pub fn active(&self) -> u32 {
        self.active.load(Ordering::Relaxed)
    }

    /// 历史峰值并发。
    #[must_use]
    pub fn peak(&self) -> u32 {
        self.peak.load(Ordering::Relaxed)
    }

    /// 被拒次数。
    #[must_use]
    pub fn rejected(&self) -> u64 {
        self.rejected.load(Ordering::Relaxed)
    }

    /// 抢一个名额；抢不到**立即**返回错误，绝不等待。
    ///
    /// `fetch_update` 而非 `fetch_add` 后回退：后者会出现「先超发再回退」的瞬时窗口，
    /// 期间峰值内存与线程数都可能冲破预算。
    ///
    /// `#[allow(deprecated)]`：新方法名 `try_update` 在 1.99 才完成改名，而本仓库
    /// `rust-version = 1.85`；跟改名会让旧工具链编译不过，留告警更划算。
    #[allow(deprecated)]
    pub fn try_acquire(&self) -> Result<Permit<'_>, LimitHit> {
        let used = self
            .active
            .fetch_update(Ordering::Acquire, Ordering::Relaxed, |current| {
                if current < self.max {
                    Some(current + 1)
                } else {
                    None
                }
            });
        match used {
            Ok(previous) => {
                self.peak.fetch_max(previous + 1, Ordering::Relaxed);
                Ok(Permit { budget: self })
            }
            Err(current) => {
                self.rejected.fetch_add(1, Ordering::Relaxed);
                Err(LimitHit::new(
                    LimitKind::Concurrency,
                    u64::from(current),
                    u64::from(self.max),
                ))
            }
        }
    }
}

/// 一个并发名额，`Drop` 时归还。
#[derive(Debug)]
pub struct Permit<'a> {
    budget: &'a ConcurrencyBudget,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        // 计数只由本类型增减，出现 0 → −1 说明有 Permit 被复制出去了（不可能：
        // 本类型无 Clone），因此下溢只可能是逻辑错误，直接 panic 比静默归零好。
        let previous = self.budget.active.fetch_sub(1, Ordering::Release);
        assert!(previous > 0, "并发名额被重复归还");
    }
}

/// 预算核算的运行态快照（进 `Limited` 状态，供报告说明「跑到哪一步被停」）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BudgetUsage {
    /// 已返回记录数
    pub records: u64,
    /// 已扫描字节
    pub scanned_bytes: u64,
    /// 已耗时毫秒
    pub elapsed_ms: u64,
    /// 起始内存（字节），测不到为 0 且 `memory_baseline_measured = false`
    pub memory_baseline: u64,
    /// 内存基线是否实测成功
    pub memory_baseline_measured: bool,
}

/// 一次查询的预算执行器。
///
/// 生命周期 = 一次查询。非 `Sync`，因为「已用记录数」这类累加必须与批次循环同序，
/// 跨线程共享一份 `Budget` 本身就是一种越并发边界的实现。
#[derive(Debug)]
pub struct Budget {
    limits: QueryLimits,
    started: Instant,
    baseline: Option<u64>,
    memory_source: Option<&'static str>,
    memory_error: Option<String>,
    records: u64,
    scanned_bytes: u64,
    cancel: CancelToken,
}

impl Budget {
    /// 起算：记录截止时间、内存基线并接管取消令牌。
    #[must_use]
    pub fn new(limits: QueryLimits, cancel: CancelToken) -> Self {
        let reading = sample_memory();
        Self {
            limits,
            started: Instant::now(),
            baseline: reading.bytes(),
            memory_source: match &reading {
                MemoryReading::Measured { source, .. } => Some(*source),
                MemoryReading::Unavailable { .. } => None,
            },
            memory_error: match &reading {
                MemoryReading::Unavailable { reason } => Some(reason.clone()),
                MemoryReading::Measured { .. } => None,
            },
            records: 0,
            scanned_bytes: 0,
            cancel,
        }
    }

    /// 生效的配置。
    #[must_use]
    pub const fn limits(&self) -> &QueryLimits {
        &self.limits
    }

    /// 已用量的快照。
    #[must_use]
    pub fn usage(&self) -> BudgetUsage {
        BudgetUsage {
            records: self.records,
            scanned_bytes: self.scanned_bytes,
            elapsed_ms: self.elapsed_ms(),
            memory_baseline: self.baseline.unwrap_or(0),
            memory_baseline_measured: self.baseline.is_some(),
        }
    }

    /// 已经过去的毫秒数。
    #[must_use]
    pub fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// 剩余时间预算（毫秒）。
    #[must_use]
    pub fn remaining_ms(&self) -> u64 {
        self.limits
            .max_duration_ms
            .saturating_sub(self.elapsed_ms())
    }

    /// 距截止还有多久，供需要标准库 `Duration` 的调用方使用。
    #[must_use]
    pub fn remaining(&self) -> Duration {
        Duration::from_millis(self.remaining_ms())
    }

    /// 取消令牌（交给批次循环与 worker）。
    #[must_use]
    pub fn cancel(&self) -> &CancelToken {
        &self.cancel
    }

    /// 记账一批返回行数。
    ///
    /// 返回**实际允许**的行数（可能少于请求值），让调用方能把这一批截到预算内
    /// 而不是整批丢弃——丢弃会让「拿到 999 条中的 995 条」变成「一条都没有」。
    pub fn admit_records(&mut self, want: u64) -> Result<u64, LimitHit> {
        self.check_time()?;
        self.check_cancel()?;
        let room = self.limits.max_records.saturating_sub(self.records);
        if room == 0 {
            return Err(LimitHit::new(
                LimitKind::Records,
                self.records,
                self.limits.max_records,
            ));
        }
        let taken = want.min(room);
        self.records += taken;
        Ok(taken)
    }

    /// 直接记入已交付的行数，不重做时间/取消检查。
    ///
    /// 只服务于一种场景：页已在预算内取回、到记账时才发现时间或取消命中（因
    /// `admit_records` 会先查这两项）。此时行仍会交给调用方，用量就必须照样
    /// 计入，否则 `usage.records` 会小于实际返回行数（§12.5「用量与结果一致」）。
    /// 不得用它来绕过 `max_records`——调用方必须先自行钳到剩余额度。
    pub fn account_records(&mut self, taken: u64) {
        self.records += taken;
    }

    /// 记账一段扫描量。
    pub fn admit_scan(&mut self, bytes: u64) -> Result<(), LimitHit> {
        self.scanned_bytes += bytes;
        if self.scanned_bytes > self.limits.max_scanned_bytes {
            return Err(LimitHit::new(
                LimitKind::ScannedBytes,
                self.scanned_bytes,
                self.limits.max_scanned_bytes,
            ));
        }
        Ok(())
    }

    /// 截止时间检查（每批调用一次即可，不需要每行）。
    pub fn check_time(&self) -> Result<(), LimitHit> {
        let elapsed = self.elapsed_ms();
        if elapsed > self.limits.max_duration_ms {
            return Err(LimitHit::new(
                LimitKind::Elapsed,
                elapsed,
                self.limits.max_duration_ms,
            ));
        }
        Ok(())
    }

    /// 取消检查。
    pub fn check_cancel(&self) -> Result<(), LimitHit> {
        self.cancel.check()
    }

    /// 内存检查：以「相对基线的增量」为准。
    pub fn check_memory(&self) -> MemoryCheck {
        let (Some(baseline), Some(source)) = (self.baseline, self.memory_source) else {
            return MemoryCheck::Unverified {
                reason: self
                    .memory_error
                    .clone()
                    .unwrap_or_else(|| "本平台没有内存探针".to_string()),
            };
        };
        let reading = sample_memory();
        let MemoryReading::Measured { bytes, .. } = reading else {
            return MemoryCheck::Unverified {
                reason: "起算时有探针、检查时探针失效".to_string(),
            };
        };
        let growth = bytes.saturating_sub(baseline);
        if growth > self.limits.max_memory_bytes {
            MemoryCheck::Exceeded {
                hit: LimitHit::new(LimitKind::Memory, growth, self.limits.max_memory_bytes),
                reading: MemoryReading::Measured { bytes, source },
            }
        } else {
            MemoryCheck::Within(MemoryReading::Measured { bytes, source })
        }
    }

    /// 一次性检查时间 + 取消 + 内存三件事，返回首个命中。
    ///
    /// 顺序有意义：先取消（用户意图优先）、再时间（最容易命中）、最后内存
    /// （要发一次系统调用）。
    pub fn check_deadline(&self) -> Option<LimitHit> {
        self.check_cancel()
            .err()
            .or_else(|| self.check_time().err())
            .or_else(|| match self.check_memory() {
                MemoryCheck::Exceeded { hit, .. } => Some(hit),
                _ => None,
            })
    }
}

/// 读一次进程内存实测（§12.5 第 4 项的唯一数据来源）。
///
/// 用 `conservative_bytes()`：macOS 的 `getrusage` 只给历史峰值，此时峰值就是能拿到
/// 的最贴近当前值的量，宁可高报也不低估。
#[must_use]
pub fn sample_memory() -> MemoryReading {
    match jpa_kernel::process_memory() {
        Ok(sample) => MemoryReading::Measured {
            bytes: sample.conservative_bytes(),
            source: sample.source,
        },
        Err(error) => MemoryReading::Unavailable {
            reason: error.to_string(),
        },
    }
}

/// 一项没有被执行的限制及其原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnenforcedLimit {
    /// 未执行的维度
    pub kind: LimitKind,
    /// 为什么执行不了
    pub reason: String,
}

/// 六项限制的执行审计。
///
/// 为什么需要它而不是只返回 `Limited`：调用方（以及最后的验收报告）必须能区分
/// 「查了，没超」与「根本没查」。前者是可以拿去做结论的证据，后者不是。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LimitAudit {
    /// 实际生效的维度
    pub enforced: Vec<LimitKind>,
    /// 未能生效的维度及原因
    pub unenforced: Vec<UnenforcedLimit>,
}

impl LimitAudit {
    /// 六项是否全部生效。
    ///
    /// 不是 `const fn`：`<[T]>::is_empty` 到 1.87 才成为 const，本仓库 MSRV 1.85。
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.unenforced.is_empty()
    }

    /// 某维度是否被执行过。
    #[must_use]
    pub fn was_enforced(&self, kind: LimitKind) -> bool {
        self.enforced.contains(&kind)
    }

    /// 一行摘要（进报告的「限制执行情况」节）。
    pub fn describe(&self) -> String {
        if self.unenforced.is_empty() {
            return "6/6 限制已执行".to_string();
        }
        let missing: Vec<&str> = self
            .unenforced
            .iter()
            .map(|item| item.kind.label())
            .collect();
        format!(
            "{}/6 限制已执行，未执行: {}",
            LimitKind::ALL.len() - missing.len(),
            missing.join(",")
        )
    }
}

/// 查询终态：完整取回，还是在某个预算上被截断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryStatus {
    /// 未触发任何限制
    Complete,
    /// 触发限制，结果为**部分结果**
    Limited(LimitHit),
}

impl QueryStatus {
    /// 是否被截断。
    #[must_use]
    pub const fn is_limited(&self) -> bool {
        matches!(self, QueryStatus::Limited(_))
    }

    /// 命中的维度（完整时为 `None`）。
    #[must_use]
    pub const fn hit(&self) -> Option<&LimitHit> {
        match self {
            QueryStatus::Complete => None,
            QueryStatus::Limited(hit) => Some(hit),
        }
    }

    /// 一行说明，供报告与 CLI 直接打印。
    pub fn describe(&self) -> String {
        match self {
            QueryStatus::Complete => "COMPLETE".to_string(),
            QueryStatus::Limited(hit) => format!("LIMITED({})", hit.kind.label()),
        }
    }
}
