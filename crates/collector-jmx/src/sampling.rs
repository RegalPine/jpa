//! 采样调度（`JPA-03-002 §8`）。
//!
//! 本模块只回答四个问题：**什么时候该采**、**这轮采不完怎么办**、**一次请求最多
//! 能带多少属性**、**四类超时分别怎么处理**。它不启动进程、不碰 socket、不写库
//! （`§15.4` 把「采集任务调度」给 Rust 核心，把「Bridge 进程管理」给 `bridge.rs`，
//! 把「数据持久化」给 `application`）。全部判定都是**纯函数 + 显式状态**，因为
//! 一个读墙钟的调度器在 CI 上必然是不稳定的（P7 风险表 R-67 同族）。
//!
//! # 为什么间隔表不住在这里
//!
//! `§8.1` 的十个采集组是**按 MBean 分组**的，而每个 MBean 的属性规则表住在
//! [`crate::metrics::MBeanKey`] 里，其 `default_interval_seconds()` 就是 `§8.1`
//! 的那十个数字。若本模块再抄一份字面量，就会出现「调度按 5 s 跑、规则表按 10 s
//! 声明」这种两处都对、合起来错的分歧。因此 [`SamplingGroup::interval`] 是**从
//! 成员键派生**的，而 `§8.1` 的字面值只在 [`tests`] 里出现一次（作为反证基准）。
//!
//! # 背压的取舍（`§8.4` 尾句 + 计划 §Stage 4）
//!
//! 采集慢于周期时**丢这一轮并计数**，绝不排队。排队会让一个已经卡住的 JMX 连接
//! 攒出一串注定过期的请求，等它恢复时把目标 JVM 再压一次——这正是 `§8.3` 尾句
//! 「不能为减少请求而无限制扩大单次读取范围」在时间维度上的同一种错。
//!
//! # 丢弃计数为什么是实例字段而不是全局原子量
//!
//! POC-15 的实测教训：全局原子量会被并发测试污染，既造假红又造假绿。调度器本身
//! 就是「每目标一份」的状态，计数跟着它走天然正确，不需要 `thread_local!`。

use jpa_kernel::{Duration, JpaError, Timestamp};

use crate::metrics::MBeanKey;

// ───────────────────────────── §8.1 采样分组 ─────────────────────────────

/// `§8.1` 的采集组（十行）。
///
/// 每一行都对应规范原文的一个「默认间隔」列值；`ThreadDetail` 与 `Extension`
/// 两行原文写的是「按需」，因此它们的 [`SamplingGroup::interval`] 是 `None`
/// 而**不是**某个大数——`None` 能进类型判断，`Some(3600)` 会被读成「每小时一次」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SamplingGroup {
    /// 「JVM 基础状态 10 秒」：Uptime、版本等
    JvmBasics,
    /// 「CPU 指标 5 秒」：进程与系统 CPU
    Cpu,
    /// 「Heap/Non-Heap 5 秒」：内存使用情况
    Heap,
    /// 「Memory Pool 10 秒」：内存池状态
    MemoryPool,
    /// 「GC 指标 5 秒」：累计值差分
    Gc,
    /// 「线程数量 5 秒」：线程统计
    ThreadCount,
    /// 「线程详细信息 按需」：不作为默认高频任务
    ThreadDetail,
    /// 「类加载 10 秒」：类加载统计
    ClassLoading,
    /// 「Buffer Pool 10 秒」：Buffer 状态
    BufferPool,
    /// 「扩展 MBean 按需」：需要能力检测
    Extension,
}

impl SamplingGroup {
    /// `§8.1` 的十行全表。
    pub const ALL: [SamplingGroup; 10] = [
        SamplingGroup::JvmBasics,
        SamplingGroup::Cpu,
        SamplingGroup::Heap,
        SamplingGroup::MemoryPool,
        SamplingGroup::Gc,
        SamplingGroup::ThreadCount,
        SamplingGroup::ThreadDetail,
        SamplingGroup::ClassLoading,
        SamplingGroup::BufferPool,
        SamplingGroup::Extension,
    ];

    /// 规范原文的组名（报告与 PoC 表用，不用裸下标）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            SamplingGroup::JvmBasics => "JVM_BASICS",
            SamplingGroup::Cpu => "CPU",
            SamplingGroup::Heap => "HEAP",
            SamplingGroup::MemoryPool => "MEMORY_POOL",
            SamplingGroup::Gc => "GC",
            SamplingGroup::ThreadCount => "THREAD_COUNT",
            SamplingGroup::ThreadDetail => "THREAD_DETAIL",
            SamplingGroup::ClassLoading => "CLASS_LOADING",
            SamplingGroup::BufferPool => "BUFFER_POOL",
            SamplingGroup::Extension => "EXTENSION",
        }
    }

    /// 「按需」组（`§8.1` 里默认间隔列写「按需」的两行）。
    #[must_use]
    pub const fn is_on_demand(self) -> bool {
        matches!(self, SamplingGroup::ThreadDetail | SamplingGroup::Extension)
    }

    /// 本组的成员 MBean 键（从 [`MBeanKey::ALL`] 反查，不另立名单）。
    #[must_use]
    pub fn keys(self) -> Vec<MBeanKey> {
        MBeanKey::ALL
            .iter()
            .copied()
            .filter(|key| Self::of(*key) == self)
            .collect()
    }

    /// 某个键属于哪个组（`§8.1` 的分组语义在此落定）。
    ///
    /// `Compilation` 落在 `JvmBasics`：`§8.1` 没有单列编译组，而它的两个属性
    /// （编译时间 / 编译中方法）与「JVM 基础状态」同为低频累计量。这是一处
    /// 规范留白，登记为偏差而不是默默丢掉这个 MBean。
    #[must_use]
    pub const fn of(key: MBeanKey) -> Self {
        match key {
            MBeanKey::Runtime | MBeanKey::Compilation => SamplingGroup::JvmBasics,
            MBeanKey::OperatingSystem => SamplingGroup::Cpu,
            MBeanKey::Memory => SamplingGroup::Heap,
            MBeanKey::MemoryPool => SamplingGroup::MemoryPool,
            MBeanKey::GarbageCollector => SamplingGroup::Gc,
            MBeanKey::Threading => SamplingGroup::ThreadCount,
            MBeanKey::ClassLoading => SamplingGroup::ClassLoading,
            MBeanKey::BufferPool => SamplingGroup::BufferPool,
        }
    }

    /// 本组的默认间隔（派生自成员键的 `§8.1` 声明值）。
    ///
    /// 取成员最小值：一个组里若混进一个 5 s 键和一个 10 s 键，按 10 s 跑会让
    /// 前者永远慢一倍，按 5 s 跑则两边都不欠。**没有成员**（两个按需组）返回
    /// `None`；有成员但全部 `None` 同样返回 `None`（不可能，故由用例兜住）。
    #[must_use]
    pub fn interval(self) -> Option<Duration> {
        let mut best: Option<u64> = None;
        for key in self.keys() {
            if let Some(seconds) = key.default_interval_seconds() {
                best = Some(best.map_or(seconds, |current| current.min(seconds)));
            }
        }
        best.and_then(|seconds| {
            Duration::from_secs(i64::try_from(seconds).unwrap_or(i64::MAX)).ok()
        })
    }
}

// ───────────────────────────── §8.2 抖动上限 ─────────────────────────────

/// 抖动策略（`§8.2`「独立采样组」+ 计划「固定间隔 + 抖动上限」）。
///
/// 抖动必须**有界且可复现**：无界抖动会让「5 秒一次」在报告里说不清是第几秒，
/// 而不可复现的抖动（读随机数）会让调度用例变成随机用例。这里用一个纯哈希把
/// `(组, 轮次)` 映射到 `[-cap, +cap]`，同输入同输出，跨进程也一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Jitter {
    cap: Duration,
}

impl Default for Jitter {
    fn default() -> Self {
        // `§8.1` 明确「上述频率属于默认建议，不是固定协议要求」，但没给抖动数值。
        // 取 1 s：相对最短默认间隔（5 s）是 20 %，足以打散多个采集器对齐的尖峰，
        // 又不会让任一组的实际周期偏离到无法在报告里解释。
        Self {
            cap: Duration::from_nanos(1_000_000_000),
        }
    }
}

impl Jitter {
    /// 指定抖动上限（负值归零：负抖动等于「提前」，与「延后」合起来是双向漂移，
    /// 而调度器只承诺一个方向的偏移可解释）。
    #[must_use]
    pub const fn with_cap(cap: Duration) -> Self {
        Self {
            cap: if cap.is_negative() {
                Duration::ZERO
            } else {
                cap
            },
        }
    }

    /// 上限原值。
    #[must_use]
    pub const fn cap(self) -> Duration {
        self.cap
    }

    /// 某一轮的抖动偏移（毫秒，可正可负，绝对值不超过上限）。
    ///
    /// 哈希用 splitmix64 的压缩步：调度不需要密码学强度，需要的是一维输入下
    /// 低位也均匀（轮号逐个加一时不能出现周期性同偏移，否则等于没抖）。
    #[must_use]
    pub fn offset_ms(self, group: SamplingGroup, round: u64) -> i64 {
        if self.cap.is_zero() {
            return 0;
        }
        let mut word = round.wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ (group as u64).wrapping_mul(0xD6E8_FEB8_6659_FD93);
        word ^= word >> 30;
        word = word.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        word ^= word >> 27;
        word = word.wrapping_mul(0x94D0_49BB_1331_11EB);
        word ^= word >> 31;
        let bound = self.cap.as_millis().max(1);
        let span = (bound as u64).saturating_mul(2).saturating_add(1);
        (word % span) as i64 - bound
    }

    /// 有效周期 = 基础周期 + 抖动，**下限钳到 1 ms**。
    ///
    /// 钳下限而不是报错：轮号 + 抖动为负只在「cap 大于基础间隔」这种配置
    /// 下出现，此时用户要的是「别太频繁」，负的周期会被读成「立刻再来一次」——
    /// 一个把抖动配反的调用方拿到 0 周期等于拿到了拒绝服务的按钮。
    #[must_use]
    pub fn effective(self, base: Duration, group: SamplingGroup, round: u64) -> Duration {
        let shifted = base
            .as_millis()
            .saturating_add(self.offset_ms(group, round));
        Duration::from_nanos(shifted.max(1).saturating_mul(1_000_000))
    }
}

// ───────────────────────────── §8.2/§8.4 背压 ─────────────────────────────

/// 一轮请求的准入结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    /// 放行
    Admit,
    /// 在途已满 ⇒ **丢这一轮**，不排队
    ///
    /// 带的是**尝试序号**（本目标第几次敲闸门），不是采样轮次号：轮次属于
    /// 具体的组（`Tick::Due::round`），而闸门不知道是哪个组在敲。两套编号
    /// 故意不同名，混为一谈会让「GC 组第 3 轮」与「本目标第 17 次尝试」在
    /// 报告里指同一个数（用例
    /// `attempt_numbers_and_round_numbers_are_different_axes` 钉住）。
    Skipped {
        /// 被丢的尝试序号（从 1 起）
        attempt: u64,
        /// 当时在途请求数
        in_flight: usize,
    },
}

impl Admission {
    /// 是否放行。
    #[must_use]
    pub const fn is_admitted(self) -> bool {
        matches!(self, Admission::Admit)
    }
}

/// 在途请求闸门（`§8.2`「并发请求限制」+「背压」）。
///
/// 计数是**实例字段**：一个目标一个闸门，跨目标互不影响（一个卡死的 JVM 不得
/// 占住另一个 JVM 的额度）。这与 `§15.4` 的「采集任务调度」按目标隔离的要求同形。
#[derive(Debug, Clone)]
pub struct Backpressure {
    capacity: usize,
    in_flight: usize,
    attempts: u64,
    dropped: u64,
    /// 因背压被丢的尝试序号（最多留最近 16 个，供报告对齐时间轴）
    recent_skips: Vec<u64>,
}

impl Default for Backpressure {
    fn default() -> Self {
        Self::new(1)
    }
}

impl Backpressure {
    /// 指定在途上限。`0` 归一为 `1`——零容量等于永久拒绝，而那一定是配置错误，
    /// 静默接受会让「一个点都没采到」看起来像目标 JVM 的问题。
    #[must_use]
    pub const fn new(capacity: usize) -> Self {
        Self {
            capacity: if capacity == 0 { 1 } else { capacity },
            in_flight: 0,
            attempts: 0,
            dropped: 0,
            recent_skips: Vec::new(),
        }
    }

    /// 取一轮许可（放行即占用一个名额）。
    pub fn try_admit(&mut self) -> Admission {
        self.attempts += 1;
        if self.in_flight >= self.capacity {
            let attempt = self.attempts;
            self.dropped += 1;
            if self.recent_skips.len() >= 16 {
                self.recent_skips.remove(0);
            }
            self.recent_skips.push(attempt);
            return Admission::Skipped {
                attempt,
                in_flight: self.in_flight,
            };
        }
        self.in_flight += 1;
        Admission::Admit
    }

    /// 归还名额（请求完成或超时后必须调；漏调等于自锁）。
    pub fn release(&mut self) {
        self.in_flight = self.in_flight.saturating_sub(1);
    }

    /// 当前在途数。
    #[must_use]
    pub const fn in_flight(&self) -> usize {
        self.in_flight
    }

    /// 累计丢弃轮次（**不得静默**：非零即须进 `CollectionResult.dropped.points`）。
    #[must_use]
    pub const fn dropped(&self) -> u64 {
        self.dropped
    }

    /// 最近被丢的尝试序号（旧→新）。
    #[must_use]
    pub fn recent_skips(&self) -> &[u64] {
        &self.recent_skips
    }

    /// 完整度（放行数 / 尝试数），交 `PartialResult` 的 `confidence_limit` 口径。
    #[must_use]
    pub const fn ratio(&self) -> (u64, u64) {
        (self.attempts.saturating_sub(self.dropped), self.attempts)
    }
}

// ───────────────────────────── §8.3 请求合并 ─────────────────────────────

/// 单次读取的属性数上限。
///
/// `§8.3` 尾句「不能为减少请求而无限制扩大单次读取范围」是一个**方向**正确的
/// 约束但没有给数。这里给 64：九个标准 MBean 的候选属性合计约 50 项（见
/// `§3` 各节列表），64 足够一次读完一个 MBean 的全部候选而不跨 MBean 拼盘，
/// 同时离 `protocol::MAX_FRAME_BYTES` 的响应侧风险还有余量。超出即**分批**，
/// 不是截断——截断会让一个 MBean 的属性少一半而质量位仍是 VALID。
pub const MAX_ATTRIBUTES_PER_REQUEST: usize = 64;

/// 合并策略（`§8.3` 四条）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergePolicy {
    /// 单次读取的属性数上限
    pub max_attributes_per_request: usize,
    /// 是否合并同一采样周期内对同一 MBean 的重复读取（第 2 条）
    pub dedupe_within_cycle: bool,
}

impl Default for MergePolicy {
    fn default() -> Self {
        Self {
            max_attributes_per_request: MAX_ATTRIBUTES_PER_REQUEST,
            dedupe_within_cycle: true,
        }
    }
}

impl MergePolicy {
    /// 校验配置（`0` 是必须拒的：属性上限为 0 意味着任何请求都拆不出批）。
    pub fn validate(self) -> Result<(), JpaError> {
        if self.max_attributes_per_request == 0 {
            return Err(JpaError::invalid_input(
                "单次属性读取上限不得为 0：那等于禁掉一切采集",
            ));
        }
        Ok(())
    }

    /// 把一个对象的属性列表切成请求批（第 1、3、4 条）。
    ///
    /// 批边界只在**同一 object_name 内**切开：跨对象合并属性名会让响应里的
    /// `object_name` 单值形状失效（`normalizer::AttributeSnapshot::decode` 就要求
    /// 每份 result 对应一个对象），省下的请求数换来的是不可解码的响应。
    #[must_use]
    pub fn batches<'a>(
        &self,
        object_name: &'a str,
        attributes: &'a [&'a str],
    ) -> Vec<RequestBatch<'a>> {
        let limit = self.max_attributes_per_request.max(1);
        let chunks: Vec<&[&'a str]> = attributes.chunks(limit).collect();
        let total = chunks.len();
        chunks
            .into_iter()
            .enumerate()
            .map(|(index, slice)| RequestBatch {
                object_name,
                attributes: slice,
                index,
                // 每一批都得带总批数：只在末批填值的话，前几批看上去就是
                // 「单批请求」，下游会把未收齐的中间结果当成一轮的结束。
                total,
            })
            .collect()
    }

    /// 同一周期内的重复属性去重（第 2 条「避免重复读取相同 MBean 属性」）。
    ///
    /// 保序去重：属性顺序是规则表的输入顺序，乱序会让差分台账的键序与批次号
    /// 在两次运行之间漂移。
    #[must_use]
    pub fn dedupe<'a>(&self, attributes: &'a [&'a str]) -> Vec<&'a str> {
        if !self.dedupe_within_cycle {
            return attributes.to_vec();
        }
        let mut seen: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        attributes
            .iter()
            .copied()
            .filter(|name| seen.insert(*name))
            .collect()
    }
}

/// 一批请求的意图（`object_name` + 属性切片）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestBatch<'a> {
    /// 目标 MBean
    pub object_name: &'a str,
    /// 本批属性名
    pub attributes: &'a [&'a str],
    /// 批序号（从 0 起）
    pub index: usize,
    /// 该对象的总批数（**每批都带**，因此任一批单独拿出也能判「收齐了没有」）
    pub total: usize,
}

impl RequestBatch<'_> {
    /// 是否为分批中的非末批（非末批的响应不得被当成一轮的结束）。
    #[must_use]
    pub const fn is_continuation(&self) -> bool {
        self.index + 1 < self.total
    }
}

// ───────────────────────────── §8.4 四类超时 ─────────────────────────────

/// 四类超时 + 响应大小上限（`§8.4` 前四条）。
///
/// 四个值**分开存**而不是共用一个：Connect 超时管的是「桥连不上目标」，Read
/// 管的是「单个属性读不回」，Operation 管的是「整轮操作没结束」。合成一个值
/// 会让「目标 JVM 停顿导致属性读慢」与「根本没开 JMX 端口」报成同一个错，
/// 而这两条在 §16.4 的 7 态表里是两行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// 建连超时
    pub connect: Duration,
    /// 单属性读超时
    pub read: Duration,
    /// 整轮操作超时
    pub operation: Duration,
    /// 单次响应上限（字节）
    pub max_response_bytes: usize,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_nanos(10_000_000_000),
            read: Duration::from_nanos(5_000_000_000),
            operation: Duration::from_nanos(30_000_000_000),
            // 与 `protocol::MAX_FRAME_BYTES` 同量级但更小：桥侧先拒比 Rust 侧
            // 解到一半再中毒更早暴露问题（`FrameStream::push` 的中毒是终态）。
            max_response_bytes: 4 * 1024 * 1024,
        }
    }
}

impl Timeouts {
    /// 校验三者单调：`read ≤ operation`、`connect ≤ operation`。
    ///
    /// 这不是洁癖：`operation = 1 s` 而 `read = 5 s` 的配置里，读超时永远不可能
    /// 先触发，于是「属性读慢」这一类失败在观测上**消失**了——只剩整轮超时，
    /// 报告会把一个慢 MBean 写成「连接正常但操作失败」。
    pub fn validate(self) -> Result<(), JpaError> {
        if self.read.as_millis() > self.operation.as_millis() {
            return Err(JpaError::invalid_input(
                "read 超时大于 operation 超时：单属性超时永远不可能先触发",
            ));
        }
        if self.connect.as_millis() > self.operation.as_millis() {
            return Err(JpaError::invalid_input(
                "connect 超时大于 operation 超时：建连失败会被读成整轮超时",
            ));
        }
        if self.max_response_bytes == 0 {
            return Err(JpaError::invalid_input(
                "响应上限为 0：任何响应都会立即超限，等于禁采",
            ));
        }
        Ok(())
    }
}

/// 超时后必须做的事（`§8.4` 后五条，逐条对应原文序号）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostTimeout {
    /// 1. 标记采集失败
    pub marked_failed: bool,
    /// 2. 保留失败原因（原文字符串，不美化）
    pub reason: String,
    /// 3. 是否把旧数据冒充新数据（必须恒为 `false`）
    ///
    /// 这个字段的存在本身就是提醒：唯一正确的值是 `false`，而写成常量 `false`
    /// 又会让「将来有人想复用这段逻辑」时失去判点。用例
    /// `a_timeout_never_recycles_the_previous_value` 钉住它恒假。
    pub recycled_stale_value: bool,
    /// 4. 退避到何时（`None` 表示不重试）
    pub retry_after: Option<Timestamp>,
    /// 5. 是否重连（按 [`ReconnectPolicy`] 决定）
    pub reconnect: bool,
}

impl PostTimeout {
    /// 构造超时后的五条动作（把「五条都要做」写成构造函数的必填参数）。
    ///
    /// 退避时长不由调用方传入而是由 `policy` 按次算：一个能随意递
    /// `backoff` 的入口会让「策略」变成装饰，而 `§8.4` 第 4 条要的是策略生效。
    #[must_use]
    pub fn new(
        reason: impl Into<String>,
        now: Timestamp,
        policy: ReconnectPolicy,
        attempt: u32,
    ) -> Self {
        // 「不再重连」时不给退避时刻：给了就是一个永远不会到来的重试时间，
        // 而上层会把它读成「稍后再试」从而建出一排空转定时器。
        let reconnect = policy.allows(attempt);
        let retry_after = reconnect
            .then(|| policy.delay_for(attempt))
            .flatten()
            .map(|delay| {
                Timestamp::from_unix_millis(
                    now.unix_millis()
                        .unwrap_or(0)
                        .saturating_add(delay.as_millis()),
                )
            });
        Self {
            marked_failed: true,
            reason: reason.into(),
            recycled_stale_value: false,
            retry_after,
            reconnect,
        }
    }
}

/// 重连策略（`§8.4` 第 5 条「根据策略决定是否重连」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconnectPolicy {
    /// 从不重连（一次性快照采集）
    Never,
    /// 最多重连 `n` 次，指数退避、上限 `cap`
    Bounded {
        /// 次数上限
        max_attempts: u32,
        /// 首次退避
        initial: Duration,
        /// 退避上限
        cap: Duration,
    },
    /// 无限重连（常驻监控），退避仍受 `cap` 钳制
    Forever {
        /// 首次退避
        initial: Duration,
        /// 退避上限
        cap: Duration,
    },
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self::Bounded {
            max_attempts: 3,
            initial: Duration::from_nanos(1_000_000_000),
            cap: Duration::from_nanos(30_000_000_000),
        }
    }
}

impl ReconnectPolicy {
    /// 第 `attempt` 次失败后的退避时长（`None` 表示不再重试）。
    ///
    /// 指数增长后**必须先跟 cap 取小再返回**：先返回再让调用方钳，等于把
    /// `2^40` 这种值交给一个 `as_millis()` 溢出路径。
    #[must_use]
    pub fn delay_for(self, attempt: u32) -> Option<Duration> {
        let (initial, cap) = match self {
            ReconnectPolicy::Never => return None,
            ReconnectPolicy::Bounded { initial, cap, .. } => (initial, cap),
            ReconnectPolicy::Forever { initial, cap } => (initial, cap),
        };
        let shifts = attempt.saturating_sub(1).min(16);
        let grown = initial.as_millis().saturating_mul(1_i64 << shifts);
        Some(Duration::from_nanos(
            grown.min(cap.as_millis()).max(0).saturating_mul(1_000_000),
        ))
    }

    /// 第 `attempt` 次失败后是否还重连。
    #[must_use]
    pub const fn allows(self, attempt: u32) -> bool {
        match self {
            ReconnectPolicy::Never => false,
            ReconnectPolicy::Bounded { max_attempts, .. } => attempt <= max_attempts,
            ReconnectPolicy::Forever { .. } => true,
        }
    }
}

// ───────────────────────────── 调度器（§8.2 全八项）─────────────────────────────

/// 一次调度询问的结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tick {
    /// 该组到期，可以发请求
    Due {
        /// 组
        group: SamplingGroup,
        /// 该组的轮次号（仅成功放行的轮次会推号）
        round: u64,
    },
    /// 还没到下一次触发时刻
    NotYet {
        /// 组
        group: SamplingGroup,
        /// 距下次触发（毫秒）
        wait_ms: i64,
    },
    /// 按需组：永不自发到期（只能由显式请求触发）
    OnDemand {
        /// 组
        group: SamplingGroup,
    },
    /// 到期但被背压丢弃
    Skipped {
        /// 组
        group: SamplingGroup,
        /// 被丢的是该组的哪一轮
        round: u64,
    },
}

impl Tick {
    /// 是否产生了实际请求。
    #[must_use]
    pub const fn is_due(self) -> bool {
        matches!(self, Tick::Due { .. })
    }
}

/// 每目标的调度器。
///
/// `§8.2` 八项的落点：独立采样组=内部 `cadence` 表按组建键；
/// 动态调整频率与用户自定义间隔=[`Self::set_interval`]；
/// 单任务超时=[`Timeouts`]（由 `bridge.rs` 使用）；并发请求限制+背压=
/// [`Backpressure`]；失败退避=[`ReconnectPolicy`]（由 `PostTimeout` 携带）；
/// 任务取消=`collector-core::lifecycle` 的取消六径，本模块不重复建状态机。
#[derive(Debug, Clone)]
pub struct Scheduler {
    /// 每组的上次触发时刻（毫秒）与轮次
    cadence: std::collections::BTreeMap<SamplingGroup, (i64, u64)>,
    /// 用户自定义间隔（毫秒）
    overrides: std::collections::BTreeMap<SamplingGroup, i64>,
    jitter: Jitter,
    pressure: Backpressure,
    /// 上一轮被闸门挡下的组（本轮优先，见 [`Self::plan`]）
    starved: Vec<SamplingGroup>,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}

/// [`Scheduler::plan`] 的产物：本轮放行的组与被闸门挡下的组。
///
/// 两个名单都是**组**粒度而不是请求粒度：`§8.2` 的「并发请求限制」按组占名额
/// （一次 `poll` 一格），而请求条数要到 `plan_round` 才知道——那笔账由调用方按
/// 同一批键算（`adapter.rs::due_keys`），这里不重复数一遍。
#[derive(Debug, Clone, Default)]
pub struct ScheduledRound {
    /// 放行并占了名额的组（顺序即敲闸门的顺序，公平性体现在这里）
    pub due: Vec<SamplingGroup>,
    /// 到期但被挡下的组（本轮没发生，`§8.2` 要计数并披露）
    pub denied: Vec<SamplingGroup>,
}

impl Scheduler {
    /// 用默认间隔构造（首轮**立即到期**：第一帧数据比等一个周期有用，且
    /// 「刚启动就静默 5 秒」在 CLI 上看起来像卡死）。
    #[must_use]
    pub fn new() -> Self {
        Self {
            cadence: std::collections::BTreeMap::new(),
            overrides: std::collections::BTreeMap::new(),
            jitter: Jitter::default(),
            pressure: Backpressure::new(1),
            starved: Vec::new(),
        }
    }

    /// 指定在途上限与抖动（`budget.parallelism` 应传进来，见用例
    /// `parallelism_comes_from_the_budget_not_from_the_machine`）。
    #[must_use]
    pub fn with_limits(jitter: Jitter, in_flight_capacity: usize) -> Self {
        Self {
            cadence: std::collections::BTreeMap::new(),
            overrides: std::collections::BTreeMap::new(),
            jitter,
            pressure: Backpressure::new(in_flight_capacity),
            starved: Vec::new(),
        }
    }

    /// 在途名额上限（披露文本要说清这个数来自并发预算，不是写死的）。
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.pressure.capacity
    }

    /// 设定某组的间隔（`§8.2`「动态调整频率」+「用户自定义间隔」）。
    pub fn set_interval(
        &mut self,
        group: SamplingGroup,
        interval: Duration,
    ) -> Result<(), JpaError> {
        if interval.is_zero() || interval.is_negative() {
            return Err(JpaError::invalid_input(format!(
                "{} 组的间隔必须为正，收到 {}",
                group.label(),
                interval.human()
            )));
        }
        self.overrides.insert(group, interval.as_millis());
        Ok(())
    }

    /// 本组当前生效间隔（覆盖值优先，否则 `§8.1` 派生值）。
    #[must_use]
    pub fn interval(&self, group: SamplingGroup) -> Option<Duration> {
        if let Some(millis) = self.overrides.get(&group) {
            return Some(Duration::from_nanos(millis.saturating_mul(1_000_000)));
        }
        group.interval()
    }

    /// 询问某组是否到期（到期即占用一个在途名额）。
    pub fn poll(&mut self, group: SamplingGroup, now: &Timestamp) -> Tick {
        if group.is_on_demand() {
            return Tick::OnDemand { group };
        }
        let Some(base) = self.interval(group) else {
            return Tick::OnDemand { group };
        };
        let now_ms = now.unix_millis().unwrap_or(0);
        let round = self.cadence.get(&group).map_or(0, |(_, round)| *round);
        if let Some((last, _)) = self.cadence.get(&group) {
            let period = self.jitter.effective(base, group, round + 1).as_millis();
            let next = last.saturating_add(period);
            if now_ms < next {
                return Tick::NotYet {
                    group,
                    wait_ms: next - now_ms,
                };
            }
        }
        match self.pressure.try_admit() {
            Admission::Admit => {
                self.cadence.insert(group, (now_ms, round + 1));
                Tick::Due {
                    group,
                    round: round + 1,
                }
            }
            // 轮次号**不推**：这一轮从未发生过，推号会让后续轮号与实现次数
            // 永性地错一位。被丢的是「本来要成为的哪一轮」。
            Admission::Skipped { .. } => Tick::Skipped {
                group,
                round: round + 1,
            },
        }
    }

    /// 归还一个在途名额（响应到手或超时放弃时调）。
    ///
    /// **一次 [`Self::poll`] 放行对应一次归还**：名额是按组占的，归还也就必须按组。
    /// 第一轮落码时归还写在了 `bridge.rs::read_round` 的请求批循环里——一个组会
    /// 展开成多批（通配族的每个实例、`MergePolicy` 的每次分批），于是「归还 8 次 /
    /// 占用 4 次」把闸门长期压在 0，`§8.2` 的并发上限形同虚设。真正的每轮归还是
    /// [`Self::release_round`]，本函数留给单点归还（`jpa monitor watch` 的点采）。
    pub fn complete(&mut self) {
        self.pressure.release();
    }

    /// 一轮收尾：归还本轮占用的全部名额。
    ///
    /// `groups` 必须是本轮 [`ScheduledRound::due`] 的长度（即实际占了名额的组数），
    /// 且**无论本轮成功、部分
    /// 失败还是编排直接报错**都要调一次——漏在错误路径上，闸门就永久少一格，
    /// 之后每一轮都被读成「背压丢弃」（自锁）。
    pub fn release_round(&mut self, groups: usize) {
        for _ in 0..groups {
            self.pressure.release();
        }
    }

    /// 一轮的调度结论：到期组（按公平序敲闸门）+ 被挡组。
    ///
    /// 为什么不直接按 [`SamplingGroup::ALL`] 的顺序逐个 [`Self::poll`]：真 JVM 首轮
    /// 实测那样会**永久饿死尾部组**。八个定时组的间隔被压到同一个值时全都到期，
    /// 而容量只有并发预算那几格；一轮结束在途归零，下一轮还是表头那几个组胜出——
    /// 被挡的组「下一轮重试」的前提（轮到它时有空位）从来不成立。表现为 GC / 线程 /
    /// 类加载 / BufferPool 四族一个点都没有，而丢弃计数一路涨。
    ///
    /// 公平的做法是把上一轮被挡的组排到本轮最前敲闸门：容量小于到期组数时，被饿的
    /// 集合在两轮之间交替，而不是固定落在表尾。这里不排队（`§8.2` 第 4 条明确要
    /// 「丢而不堆」），只换顺序——换顺序不增加任何在途请求。
    pub fn plan(&mut self, candidates: &[SamplingGroup], now: &Timestamp) -> ScheduledRound {
        let mut ordered: Vec<SamplingGroup> = Vec::with_capacity(candidates.len());
        for group in &self.starved {
            if candidates.contains(group) && !ordered.contains(group) {
                ordered.push(*group);
            }
        }
        for group in candidates {
            if !ordered.contains(group) {
                ordered.push(*group);
            }
        }
        let mut round = ScheduledRound::default();
        for group in ordered {
            match self.poll(group, now) {
                Tick::Due { .. } => round.due.push(group),
                Tick::Skipped { .. } => round.denied.push(group),
                _ => {}
            }
        }
        // 饥饿名单每轮重算：范围限定（`relevant`）已经变化的组不该继续占着优先级，
        // 否则一次被挡会污染之后所有轮的排序。
        self.starved = round.denied.clone();
        round
    }

    /// 丢弃轮次数。
    #[must_use]
    pub const fn dropped(&self) -> u64 {
        self.pressure.dropped()
    }

    /// 本轮应采的键（含按需组的显式点采）。
    ///
    /// 按需组不进默认轮询，但 `jpa monitor watch` 一类的单次采样要能指名要
    /// 线程详情——那走 [`on_demand_keys`]，不绕过 [`Self::poll`] 的背压。
    #[must_use]
    pub fn due_keys(&self, due: &[SamplingGroup]) -> Vec<MBeanKey> {
        due.iter().flat_map(|group| group.keys()).collect()
    }

    /// 按需组对应的键（`§8.1` 的两个「按需」行）。
    #[must_use]
    pub fn on_demand_keys() -> Vec<MBeanKey> {
        // 线程详细信息挂在 Threading 上；扩展 MBean 没有登记键（`§4.1` 无指标面），
        // 因此这里只有一项——空表会被读成「按需功能没实现」，故明写理由。
        vec![MBeanKey::Threading]
    }
}

// ───────────────────────────── WP-P7-007 三层保留 ─────────────────────────────

/// 三层保留策略（原始层 → 降采样层 → 过期清理）。
///
/// **本结构只产 [`jpa_domain::metric::RetentionPolicy`] 值，不执行删除**。执行者
/// 是 `storage::lifecycle::retention`（计划 §Stage 1 已钉：不建第二套清理）。
/// 之所以还要在本模块摆一层，是因为「原始层保留多久」与「采样间隔」是同一个
/// 决策的两面：5 s 间隔写 7 天 ≈ 12 万点/序列，而 60 s 聚合写 400 天只要 5.7 万
/// 点——把两层放一起，容量估算才做得出来（用例
/// `tiered_capacity_stays_within_the_stated_budget`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionTiers {
    /// 原始层策略
    pub raw: jpa_domain::metric::RetentionPolicy,
    /// 降采样层策略
    pub aggregate: jpa_domain::metric::RetentionPolicy,
    /// 降采样窗口长度（毫秒）
    pub window_ms: u64,
}

impl Default for RetentionTiers {
    fn default() -> Self {
        Self {
            raw: RetentionTiers::policy(jpa_domain::metric::RetentionClass::Raw, 7),
            aggregate: RetentionTiers::policy(jpa_domain::metric::RetentionClass::Derived, 400),
            window_ms: 60_000,
        }
    }
}

impl RetentionTiers {
    /// 一条「保留 `days` 天」的策略。
    #[must_use]
    pub fn policy(
        class: jpa_domain::metric::RetentionClass,
        days: u64,
    ) -> jpa_domain::metric::RetentionPolicy {
        jpa_domain::metric::RetentionPolicy {
            class,
            ttl_ms: Some(days.saturating_mul(86_400_000)),
            max_points: None,
        }
    }

    /// 给定间隔，原始层每序列的点数（饱和除，间隔为 0 时返回 0 而不是 panic）。
    #[must_use]
    pub fn raw_points_per_series(&self, interval_ms: u64) -> u64 {
        let Some(ttl) = self.raw.ttl_ms else {
            return 0;
        };
        if interval_ms == 0 {
            return 0;
        }
        ttl / interval_ms
    }

    /// 降采样层每序列的点数。
    #[must_use]
    pub fn aggregate_points_per_series(&self) -> u64 {
        let Some(ttl) = self.aggregate.ttl_ms else {
            return 0;
        };
        if self.window_ms == 0 {
            return 0;
        }
        ttl / self.window_ms
    }

    /// 降采样窗口（`domain` 侧的窗口形状，供 `metric_aggregate` 建行用）。
    #[must_use]
    pub fn window(&self) -> jpa_domain::metric::AggregationWindow {
        jpa_domain::metric::AggregationWindow::fixed(self.window_ms)
    }
}

// ─────────────────────────────── 用例 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::metric::RetentionClass;

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_unix_millis(millis)
    }

    /// `§8.1` 十行的字面值基准。派生自 `metrics::MBeanKey` 的间隔表必须与这张
    /// 原文表逐行相符——两处各写一份时，改一处另一处不会报错，而报告里的周期
    /// 会静默失真。
    #[test]
    fn section_8_1_intervals_match_the_spec_table() {
        let expected: [(SamplingGroup, Option<u64>); 10] = [
            (SamplingGroup::JvmBasics, Some(10)),
            (SamplingGroup::Cpu, Some(5)),
            (SamplingGroup::Heap, Some(5)),
            (SamplingGroup::MemoryPool, Some(10)),
            (SamplingGroup::Gc, Some(5)),
            (SamplingGroup::ThreadCount, Some(5)),
            (SamplingGroup::ThreadDetail, None), // 原文「按需」
            (SamplingGroup::ClassLoading, Some(10)),
            (SamplingGroup::BufferPool, Some(10)),
            (SamplingGroup::Extension, None), // 原文「按需」
        ];
        for (group, seconds) in expected {
            let actual = group.interval().map(|duration| duration.as_secs() as u64);
            assert_eq!(actual, seconds, "{} 组与 §8.1 不符", group.label());
        }
        // 全表覆盖：十行一行都不许漏（新增组时这条会红）。
        assert_eq!(SamplingGroup::ALL.len(), 10);
    }

    /// 每个登记键都必须有归属组，且分组是全函数。
    #[test]
    fn every_registered_key_belongs_to_exactly_one_group() {
        for key in MBeanKey::ALL {
            let group = SamplingGroup::of(key);
            assert!(
                group.keys().contains(&key),
                "{:?} 归到 {} 却不在该组成员里",
                key,
                group.label()
            );
        }
        // 反向：成员表不得凭空多出没有键的「幽灵组」——除两个按需组外。
        for group in SamplingGroup::ALL {
            if group.is_on_demand() {
                assert!(
                    group.keys().is_empty(),
                    "{} 是按需组，不该有默认成员",
                    group.label()
                );
            } else {
                assert!(
                    !group.keys().is_empty(),
                    "{} 组没有成员 = 永不采集",
                    group.label()
                );
            }
        }
    }

    /// 九个键必须被八个组完整覆盖（`Compilation` 的归属是规范留白，登记偏差）。
    #[test]
    fn the_group_partition_covers_all_nine_mbeans() {
        let covered: Vec<MBeanKey> = SamplingGroup::ALL
            .iter()
            .flat_map(|group| group.keys())
            .collect();
        assert_eq!(
            covered.len(),
            MBeanKey::ALL.len(),
            "有键被重复分组或有键漏分"
        );
        assert!(SamplingGroup::JvmBasics
            .keys()
            .contains(&MBeanKey::Compilation));
    }

    /// 抖动必须有界。无界抖动会让「5 秒一次」说不清是第几秒。
    #[test]
    fn jitter_never_exceeds_its_cap() {
        let jitter = Jitter::default();
        let base = Duration::from_nanos(5_000_000_000);
        for cycle in 0..5_000_u64 {
            let offset = jitter.offset_ms(SamplingGroup::Gc, cycle);
            assert!(
                offset.abs() <= jitter.cap().as_millis(),
                "第 {cycle} 轮抖动 {offset} 越界"
            );
            let effective = jitter.effective(base, SamplingGroup::Gc, cycle);
            assert!(effective.as_millis() > 0, "有效周期不得为 0 或负");
        }
    }

    /// 抖动可复现：同一 `(组, 轮次)` 必须给同一偏移，否则调度用例是随机用例。
    #[test]
    fn jitter_is_a_pure_function_of_group_and_cycle() {
        let jitter = Jitter::default();
        for group in SamplingGroup::ALL {
            for cycle in [0, 1, 7, 128, 9_999] {
                assert_eq!(
                    jitter.offset_ms(group, cycle),
                    jitter.offset_ms(group, cycle),
                    "{} 组第 {cycle} 轮的偏移不稳定",
                    group.label()
                );
            }
        }
        // 且必须真的在抖：连续轮次全同 = 等于没配抖动，而这不会被任何其他断言发现。
        let offsets: Vec<i64> = (0..20)
            .map(|cycle| jitter.offset_ms(SamplingGroup::Gc, cycle))
            .collect();
        assert!(
            offsets
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                > 5,
            "抖动退化为常量：{offsets:?}"
        );
    }

    /// 零抖动是可配的显式选项（不是「忘了配」）。
    #[test]
    fn a_zero_cap_means_no_jitter_at_all() {
        let jitter = Jitter::with_cap(Duration::ZERO);
        assert_eq!(jitter.offset_ms(SamplingGroup::Gc, 3), 0);
        // 负上限归零而不是报错：调用方给负数的意图就是「别抖」。
        assert_eq!(
            Jitter::with_cap(Duration::from_nanos(-5)).cap(),
            Duration::ZERO
        );
    }

    /// 背压丢轮而不排队（计划 §Stage 4 原文）。
    #[test]
    fn a_full_gate_drops_the_round_instead_of_queueing_it() {
        let mut pressure = Backpressure::new(2);
        assert!(pressure.try_admit().is_admitted());
        assert!(pressure.try_admit().is_admitted());
        // 名额满 ⇒ 第三次直接丢，且丢的是当前轮而不是排到队尾。
        let third = pressure.try_admit();
        assert_eq!(
            third,
            Admission::Skipped {
                attempt: 3,
                in_flight: 2
            }
        );
        assert_eq!(pressure.dropped(), 1);
        assert_eq!(pressure.in_flight(), 2, "被丢的轮次不得占名额");
        // 排空后仍按容量放行，不欠账。
        pressure.release();
        pressure.release();
        assert!(pressure.try_admit().is_admitted());
        assert_eq!(pressure.recent_skips(), [3], "被丢的尝试序号要能对齐时间轴");
    }

    /// 两套编号是分开的轴：闸门只有「第几次尝试」，组才有「第几轮」。
    ///
    /// 反例形状：把两个数字当同一个，则两个组交替采样时轮号会互相推位，
    /// 「GC 第 2 轮」实际对应目标级的第 5 次尝试，而报告里两者同名——回溯
    /// 一个缺点时就会找错行。本用例把两套编号同时抽出来对比。
    #[test]
    fn attempt_numbers_and_round_numbers_are_different_axes() {
        let mut scheduler = Scheduler::with_limits(Jitter::with_cap(Duration::ZERO), 4);
        // 四个组各跑一轮：目标级尝试到 4，而每组的轮号都是 1。
        for group in [
            SamplingGroup::Gc,
            SamplingGroup::Heap,
            SamplingGroup::Cpu,
            SamplingGroup::JvmBasics,
        ] {
            assert_eq!(scheduler.poll(group, &at(0)), Tick::Due { group, round: 1 });
        }
        // 第 5 次尝试被闸门拒（容量 4）。Heap 已经完成过第 1 轮，因此被丢的是
        // 它的第 2 轮——轮号跟着组走，不跟着目标级的尝试计数走。
        assert_eq!(
            scheduler.poll(SamplingGroup::Heap, &at(60_000)),
            Tick::Skipped {
                group: SamplingGroup::Heap,
                round: 2
            }
        );
        assert_eq!(scheduler.dropped(), 1);
        // 闸门排空后重试：拿到的仍应是第 2 轮而不是第 3 轮，丢掉的轮次不推号。
        for _ in 0..4 {
            scheduler.complete();
        }
        assert_eq!(
            scheduler.poll(SamplingGroup::Heap, &at(60_000)),
            Tick::Due {
                group: SamplingGroup::Heap,
                round: 2
            },
            "被丢的轮次不得占用轮号"
        );
    }

    /// 尾部组不得被永久饿死（真 JVM 首跑实测：八个定时组共用容量 4 时，后四组 0 点）。
    ///
    /// 反证面：把 `plan` 里「starved 优先排序」那一段删掉（回到按传入顺序敲闸门），
    /// 第二轮的 `due` 仍会是表头那四个组，本用例就红——而那恰好是首轮落码的形状。
    #[test]
    fn a_denied_group_gets_the_next_round_instead_of_starving() {
        let mut scheduler = Scheduler::with_limits(Jitter::with_cap(Duration::ZERO), 4);
        let timed: Vec<SamplingGroup> = SamplingGroup::ALL
            .into_iter()
            .filter(|group| !group.is_on_demand())
            .collect();
        assert_eq!(timed.len(), 8, "`§8.1` 的定时组应是 8 个（另两个按需）");
        // 把间隔统一压到 1 s：否则第二轮是否到期取决于各组默认值，用例就在测 `§8.1`
        // 的数值而不是测公平性。
        let one_second = Duration::from_millis(1_000).expect("1 s 是正间隔");
        for group in &timed {
            scheduler.set_interval(*group, one_second).expect("正间隔");
        }
        // 首轮八个组全都到期（无 cadence），容量 4 ⇒ 表尾四个被挡。
        let first = scheduler.plan(&timed, &at(0));
        assert_eq!(first.due, timed[..4], "首轮由表头四个组胜出");
        assert_eq!(first.denied, timed[4..], "容量只有 4，表尾四个被挡");
        scheduler.release_round(first.due.len());
        // 次轮：上一轮被挡的组必须排到最前，而不是又被表头挤掉。
        let second = scheduler.plan(&timed, &at(60_000));
        assert_eq!(
            second.due, first.denied,
            "被饿的集合必须在两轮之间交替，而不是固定在表尾"
        );
        assert_eq!(second.denied, first.due);
        // 两轮合起来八个组都轮到过：没有谁能被永久挤出去。
        let mut served = first.due.clone();
        served.extend(second.due.iter().copied());
        served.sort_unstable();
        served.dedup();
        assert_eq!(served, timed, "两轮内每个定时组都必须至少轮到一次");
        // 饥饿不免费的：被挡的那四组仍然进了丢弃账，只是不再总落在同一批组上。
        assert_eq!(scheduler.dropped(), 8, "两轮各挡 4 个组");
    }

    /// 归还必须与占用同轴（按组），不能多于占用。
    ///
    /// 反证面：`release_round` 写成按请求批次数调（首轮落码的位置），一个组展成多批
    /// 就会把 `in_flight` 饱和到 0——闸门长期读成「全空」，`§8.2` 的上限形同虚设。
    #[test]
    fn a_round_returns_exactly_the_slots_it_took() {
        let mut scheduler = Scheduler::with_limits(Jitter::with_cap(Duration::ZERO), 2);
        let round = scheduler.plan(
            &[
                SamplingGroup::Heap,
                SamplingGroup::Gc,
                SamplingGroup::Cpu,
                SamplingGroup::ThreadCount,
            ],
            &at(0),
        );
        assert_eq!(round.due.len(), 2);
        // 未归还就进下一轮：名额还全占着，即使到期组换了一批也一个都放不出。
        let blocked = scheduler.plan(&round.denied, &at(60_000));
        assert!(
            blocked.due.is_empty() && blocked.denied.len() == 2,
            "名额没还时不得放行任何组：{blocked:?}"
        );
        scheduler.release_round(round.due.len());
        assert_eq!(scheduler.capacity(), 2, "归还不得改容量");
        let revived = scheduler.plan(&round.denied, &at(60_000));
        assert_eq!(revived.due, round.denied, "归还后同一批组必须能重新放行");
    }

    /// 丢弃必须可量化进 `PartialResult`，不能只有一个总数。
    #[test]
    fn drops_are_expressible_as_a_completeness_ratio() {
        let mut pressure = Backpressure::new(1);
        for _ in 0..4 {
            let _ = pressure.try_admit();
            pressure.release();
        }
        // 四次尝试全放行（release 及时），完整度应为 4/4 而非「试了四次剩一个」。
        assert_eq!(pressure.ratio(), (4, 4));
        let _ = pressure.try_admit();
        let _ = pressure.try_admit();
        assert_eq!(pressure.dropped(), 1);
        assert_eq!(pressure.ratio(), (5, 6));
    }

    /// 容量 0 归一为 1，而不是静默拒绝一切。
    #[test]
    fn a_zero_capacity_is_read_as_a_misconfiguration_not_a_veto() {
        let mut pressure = Backpressure::new(0);
        assert!(
            pressure.try_admit().is_admitted(),
            "0 容量会让所有采集静默失败"
        );
    }

    /// `§8.2`「并发请求限制」的并行度来自预算，不是机器核数（POC-08 实测结论）。
    #[test]
    fn parallelism_comes_from_the_budget_not_from_the_machine() {
        let budget = jpa_collector_core::budget::OnlineBudget::default();
        // 预算默认值就是 POC-08 定的 4。**不与 available_parallelism() 做数值比较**：
        // 那会把一条断言建在跑门禁的机器上（核数不定的 CI 上会随机红），
        // 而真正要钉的是「调度器的容量是从参数进来的」——下面用两个不同容量
        // 跑同一个序列来反证。
        assert_eq!(budget.parallelism, 4);
        assert_eq!(
            Scheduler::default().dropped(),
            0,
            "默认调度器不起闸就不该有丢弃"
        );

        let mut scheduler = Scheduler::with_limits(
            Jitter::with_cap(Duration::ZERO),
            budget.parallelism as usize,
        );
        let mut admitted = 0;
        let mut skipped = 0;
        // 八个定时组首轮全部到期（无历史时刻），因此能否放行只取决于闸门容量。
        for group in SamplingGroup::ALL {
            match scheduler.poll(group, &at(0)) {
                Tick::Due { .. } => admitted += 1,
                Tick::Skipped { .. } => skipped += 1,
                Tick::OnDemand { group } => assert!(group.is_on_demand()),
                Tick::NotYet { .. } => panic!("首轮不应被时间拦住"),
            }
        }
        assert_eq!(
            admitted, budget.parallelism as usize,
            "放行数应等于预算并行度"
        );
        assert_eq!(skipped, 4, "八个定时组减并行度应全进丢弃计数");
        assert_eq!(scheduler.dropped(), 4);
        // 同一序列换一个容量就得换一个放行数：证明并行度是参数而不是环境量。
        let mut tight = Scheduler::with_limits(Jitter::with_cap(Duration::ZERO), 2);
        let admitted: usize = SamplingGroup::ALL
            .iter()
            .filter(|group| tight.poll(**group, &at(0)).is_due())
            .count();
        assert_eq!(admitted, 2, "并行度写死成核数时这一条不会变");
    }

    /// 按需组永不自发到期（`§8.1` 的两个「按需」行不是「低频」）。
    #[test]
    fn on_demand_groups_never_become_due_on_the_clock() {
        let mut scheduler = Scheduler::new();
        for group in [SamplingGroup::ThreadDetail, SamplingGroup::Extension] {
            for now in [0, 10_000, 86_400_000] {
                assert_eq!(
                    scheduler.poll(group, &at(now)),
                    Tick::OnDemand { group },
                    "{} 组被排进了默认轮询",
                    group.label()
                );
            }
        }
        assert_eq!(Scheduler::on_demand_keys(), vec![MBeanKey::Threading]);
    }

    /// 首轮立即到期；未满一个周期不得再来一轮。
    #[test]
    fn the_first_round_is_immediate_and_the_next_waits_a_period() {
        let mut scheduler = Scheduler::with_limits(Jitter::with_cap(Duration::ZERO), 4);
        let group = SamplingGroup::Heap;
        assert_eq!(
            scheduler.poll(group, &at(1_000)),
            Tick::Due { group, round: 1 }
        );
        // 5 s 间隔：4999 ms 时还没到期（差 4999 ms）。
        assert_eq!(
            scheduler.poll(group, &at(5_999)),
            Tick::NotYet { group, wait_ms: 1 }
        );
        scheduler.complete();
        assert_eq!(
            scheduler.poll(group, &at(6_000)),
            Tick::Due { group, round: 2 }
        );
    }

    /// 用户自定义间隔生效且必须为正（`§8.2` 第 3、4 项）。
    #[test]
    fn a_user_interval_overrides_the_default_and_must_be_positive() {
        let mut scheduler = Scheduler::with_limits(Jitter::with_cap(Duration::ZERO), 4);
        scheduler
            .set_interval(SamplingGroup::Gc, Duration::from_nanos(60_000_000_000))
            .expect("60s 合法");
        assert_eq!(
            scheduler.interval(SamplingGroup::Gc).map(|d| d.as_secs()),
            Some(60)
        );
        // 未被覆盖的组仍是 §8.1 的派生值。
        assert_eq!(
            scheduler
                .interval(SamplingGroup::BufferPool)
                .map(|d| d.as_secs()),
            Some(10)
        );
        for bad in [Duration::ZERO, Duration::from_nanos(-1)] {
            assert!(
                scheduler.set_interval(SamplingGroup::Gc, bad).is_err(),
                "0 或负间隔必须被拒：它会退化成忙等"
            );
        }
    }

    /// `§8.3` 分批只在同一对象内切，且末批要能判「收齐」。
    #[test]
    fn batching_splits_within_one_object_and_marks_the_last_batch() {
        let policy = MergePolicy {
            max_attributes_per_request: 2,
            dedupe_within_cycle: true,
        };
        let names = ["A", "B", "C"];
        let batches = policy.batches("java.lang:type=Memory", &names);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].attributes, ["A", "B"]);
        assert_eq!(batches[1].attributes, ["C"]);
        assert!(batches[0].is_continuation(), "非末批必须可判为未完成");
        assert!(!batches[1].is_continuation());
        for batch in &batches {
            assert_eq!(batch.object_name, "java.lang:type=Memory");
            assert_eq!(batch.total, 2);
        }
        assert!(MergePolicy {
            max_attributes_per_request: 0,
            dedupe_within_cycle: true
        }
        .validate()
        .is_err());
        // 单批不得被误判为「还有后续」（那会让一轮永不结束）。
        let single = MergePolicy::default().batches("x", &["A"]);
        assert_eq!(single.len(), 1);
        assert!(!single[0].is_continuation());
        // 空属性列表切成零批，而不是「一批空请求」。
        assert!(MergePolicy::default().batches("x", &[]).is_empty());
    }

    /// 去重保序（规则表输入序 = 差分台账序）。
    #[test]
    fn dedupe_keeps_the_input_order() {
        let policy = MergePolicy::default();
        let names = ["used", "committed", "used", "max", "committed"];
        assert_eq!(policy.dedupe(&names), ["used", "committed", "max"]);
        let off = MergePolicy {
            max_attributes_per_request: 64,
            dedupe_within_cycle: false,
        };
        assert_eq!(off.dedupe(&names).len(), 5, "关掉去重就该原样返回");
    }

    /// `§8.4` 的四类超时必须是四个独立值，且单调性可校验。
    #[test]
    fn the_four_timeouts_are_separate_and_monotonic() {
        let default = Timeouts::default();
        default.validate().expect("默认值自洽");
        assert_ne!(default.connect, default.read);
        assert_ne!(default.read, default.operation);
        // read > operation 会让「属性读慢」这一类失败在观测上消失。
        let bad = Timeouts {
            read: Duration::from_nanos(60_000_000_000),
            ..default
        };
        assert!(bad.validate().is_err());
        let bad_connect = Timeouts {
            connect: Duration::from_nanos(60_000_000_000),
            ..default
        };
        assert!(bad_connect.validate().is_err());
        assert!(Timeouts {
            max_response_bytes: 0,
            ..default
        }
        .validate()
        .is_err());
    }

    /// `§8.4` 第 3 条「不将旧数据冒充新数据」——超时路径没有复用旧值的通道。
    #[test]
    fn a_timeout_never_recycles_the_previous_value() {
        let action = PostTimeout::new(
            "READ_TIMEOUT: java.lang:type=GarbageCollector",
            at(10_000),
            ReconnectPolicy::default(),
            1,
        );
        assert!(action.marked_failed, "第 1 条：必须标失败");
        assert!(!action.recycled_stale_value, "第 3 条：旧值不得冒充新值");
        assert_eq!(
            action.reason, "READ_TIMEOUT: java.lang:type=GarbageCollector",
            "第 2 条：原样保留"
        );
        assert_eq!(
            action.retry_after,
            Some(at(11_000)),
            "第 4 条：退避到具体时刻"
        );
        assert!(action.reconnect, "第 5 条：Bounded 首轮允许重连");
    }

    /// 退避指数增长且受上限钳制；`Never` 不给退避时刻。
    #[test]
    fn backoff_grows_and_is_clamped() {
        let policy = ReconnectPolicy::Bounded {
            max_attempts: 3,
            initial: Duration::from_nanos(1_000_000_000),
            cap: Duration::from_nanos(10_000_000_000),
        };
        assert_eq!(policy.delay_for(1).map(|d| d.as_secs()), Some(1));
        assert_eq!(policy.delay_for(2).map(|d| d.as_secs()), Some(2));
        assert_eq!(policy.delay_for(3).map(|d| d.as_secs()), Some(4));
        assert_eq!(
            policy.delay_for(30).map(|d| d.as_secs()),
            Some(10),
            "必须钳到 cap"
        );
        assert!(policy.allows(3) && !policy.allows(4));
        assert_eq!(ReconnectPolicy::Never.delay_for(1), None);
        assert!(!ReconnectPolicy::Never.allows(1));
        assert!(ReconnectPolicy::Forever {
            initial: Duration::from_nanos(1_000_000_000),
            cap: Duration::from_nanos(1_000_000_000),
        }
        .allows(u32::MAX));
    }

    /// `Never` 策略下的超时动作仍要做前四条，只是不重连。
    #[test]
    fn a_no_reconnect_timeout_still_reports_the_other_four() {
        let action = PostTimeout::new("CONNECT_TIMEOUT", at(5_000), ReconnectPolicy::Never, 1);
        assert!(action.marked_failed);
        assert!(action.retry_after.is_none());
        assert!(!action.reconnect);
    }

    /// 重连次数用尽后不得留一个「永远不会到来的重试时刻」。
    ///
    /// `delay_for` 对 `Bounded` 永远给值（只受 cap 钳制），而 `allows` 会转假；
    /// 两者不相乘时上层会读到一个合法时间 + `reconnect=false` 的矛盾体，
    /// 并很容易只取时间那一半而建出一排空转定时器。
    #[test]
    fn an_exhausted_reconnect_gives_no_retry_moment() {
        let policy = ReconnectPolicy::Bounded {
            max_attempts: 2,
            initial: Duration::from_nanos(1_000_000_000),
            cap: Duration::from_nanos(10_000_000_000),
        };
        assert!(policy.delay_for(3).is_some(), "退避时长本身仍可算");
        let action = PostTimeout::new("READ_TIMEOUT", at(20_000), policy, 3);
        assert!(!action.reconnect);
        assert!(action.retry_after.is_none(), "不再重连就不该有重试时刻");
        // 未用尽时两者同真，且时刻 = now + 退避。
        let within = PostTimeout::new("READ_TIMEOUT", at(20_000), policy, 2);
        assert!(within.reconnect);
        assert_eq!(within.retry_after, Some(at(22_000)));
    }

    /// WP-P7-007：三层保留策略只产值不执行，且容量估算要能算出来说话。
    #[test]
    fn tiered_capacity_stays_within_the_stated_budget() {
        let tiers = RetentionTiers::default();
        // 5 s 原始层写 7 天 = 120 960 点/序列；60 s 降采样写 400 天 = 576 000 点。
        assert_eq!(tiers.raw_points_per_series(5_000), 120_960);
        assert_eq!(tiers.aggregate_points_per_series(), 576_000);
        assert_eq!(tiers.raw.ttl_ms, Some(7 * 86_400_000));
        assert_eq!(tiers.aggregate.class, RetentionClass::Derived);
        // 间隔为 0（非法配置）不得 panic，也不得给出天文数字。
        assert_eq!(tiers.raw_points_per_series(0), 0);
        // 未声明 TTL ⇒ 点数不可估，读 0 而不是「无穷」。
        let undeclared = RetentionTiers {
            raw: jpa_domain::metric::RetentionPolicy::undeclared(RetentionClass::Raw),
            ..RetentionTiers::default()
        };
        assert_eq!(undeclared.raw_points_per_series(5_000), 0);
        // 到期判定仍由 domain 侧的纯谓词负责（本模块不提供删除动作）。
        assert!(tiers.raw.is_expired_at(0, 7 * 86_400_000));
        assert!(!tiers.raw.is_expired_at(0, 7 * 86_400_000 - 1));
        assert_eq!(tiers.window().duration_ms, Some(60_000));
    }
}
