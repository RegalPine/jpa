//! JMX 桥编排（`JPA-03-002 §9.4` 连接生命周期 + `§15.3/§15.5` 的请求面）。
//!
//! 本模块是 Rust 侧**唯一**与 `JmxBridge.java` 对话的地方。它做四件事：把规则表
//! 翻成请求行、校验响应行的契约、把响应交给 `normalizer` 解码、按 `§9.4` 维护
//! 连接阶段。它**不**解析属性值（那是 `normalizer`）、不排周期（那是 `sampling`）、
//! 不起进程也不读管道（那是 `jpa-collector-core::bridge` 的进程监督）。
//!
//! # 传输层是抽象的，理由不是「以后好换实现」
//!
//! [`BridgeTransport`] 存在的第一原因是**门禁必须在没有 JDK 的机器上全绿**
//! （计划 §Stage 4 出口 + §Stage 9.1「用录制夹具与假 bridge」）。第二原因更要紧：
//! 有了它，§9.4 的每一次状态迁移、`§8.4` 的每一条超时后动作都能被确定性触发。
//! 真实 JVM 下的不稳定（P7 风险表 R-67）由 PoC 二进制承担，不进 crate 集成测试。
//!
//! # 为什么「合并请求」不引入新的操作名
//!
//! `§8.3` 的「相同采样周期内尽可能合并请求」在 JMX 里的正确落点是
//! `MBeanServer.getAttributes(name, attrs)`——**一次调用读一个对象的多个属性**，
//! 也就是 `§15.5` 消息示例里 `attributes` 是数组的原因。把多个 `object_name`
//! 塞进一次请求并不能少花 JMX 往返（服务端仍逐对象取），却会让响应丢掉
//! `object_name` 单值形状，而 [`normalizer::AttributeSnapshot::decode`] 要靠它
//! 写指标点的来源。所以本模块按对象发请求、按周期去重属性，省的是**重复读**
//! 而不是**请求数**——这是一处刻意的口径选择，不是没读到 `§8.3`。

use std::collections::BTreeMap;

use jpa_collector_core::protocol::{self, BridgeRequest, BridgeResponse, Frame};
use jpa_kernel::{JpaError, Timestamp};

use crate::metrics::{MBeanKey, MetricCatalog};
use crate::normalizer::{AttributeSnapshot, Normalized, Normalizer};
use crate::sampling::{MergePolicy, PostTimeout, ReconnectPolicy, Scheduler, Timeouts};

// ───────────────────────────── 操作名（与 Java 侧逐字对齐）─────────────────────────────

/// 请求行的 `operation` 取值。**这里的字符串与 `JmxBridge.java` 的分派表是同一份
/// 事实的两处写法**，因此由用例 [`tests::operation_names_match_the_java_dispatch_table`]
/// 拿 Java 源文件的字面量做交叉核对，而不是只在本侧自证。
pub mod operation {
    /// 存活探测（也是心跳的应答）
    pub const PING: &str = "ping";
    /// 握手：回 JVM 版本串、PID、启动时刻，供 `CollectionTarget` 二次身份校验
    pub const GET_INFO: &str = "get_info";
    /// MBean 发现（`§15.3` 第 3 条）
    pub const LIST_MBEANS: &str = "list_mbeans";
    /// 属性读取（`§15.5` 消息示例的原文操作名）
    pub const READ_ATTRIBUTES: &str = "read_attributes";
    /// 线程详情（`§3.7` 的 `getAllThreadIds` + `getThreadInfo`）
    ///
    /// 这是 `§15.3` 十条职责**没覆盖**的一条：属性读取不包含接口方法调用。
    /// 计划要求的「Thread 状态计数」只能由它产出，故在此扩展并登记偏差。
    pub const READ_THREAD_INFO: &str = "read_thread_info";
    /// 优雅关闭连接（`§15.3` 第 10 条「连接关闭」）
    pub const SHUTDOWN: &str = "shutdown";
}

// ───────────────────────────── §9.4 连接生命周期 ─────────────────────────────

/// 连接阶段（`§9.4` 状态图的五个工作态 + 三个终止态）。
///
/// 原文的箭头是 `DISCONNECTED → CONNECTING → CONNECTED → DEGRADED → RECONNECTING
/// → CONNECTED`，终止态另列三条。这里把它做成**显式迁移表**而不是散在 `if` 里，
/// 因为「从 CLOSED 回到 CONNECTING」这种边一旦被顺手写出来，一个已取消的会话
/// 就会在后台重新连上目标——那是取消语义最坏的失效方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConnectionPhase {
    /// 尚未连接
    Disconnected,
    /// 建连中
    Connecting,
    /// 已连接且属性可读
    Connected,
    /// 已连接但部分属性读不到（`§13.3` 的部分成功）
    Degraded,
    /// 断线后重连中
    Reconnecting,
    /// 正常结束
    Closed,
    /// 不可恢复失败
    Failed,
    /// 被取消（`§15.4` 的取消路径）
    Cancelled,
}

impl ConnectionPhase {
    /// 八态全表。
    pub const ALL: [ConnectionPhase; 8] = [
        ConnectionPhase::Disconnected,
        ConnectionPhase::Connecting,
        ConnectionPhase::Connected,
        ConnectionPhase::Degraded,
        ConnectionPhase::Reconnecting,
        ConnectionPhase::Closed,
        ConnectionPhase::Failed,
        ConnectionPhase::Cancelled,
    ];

    /// 规范原文标签（PoC 表与报告用）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            ConnectionPhase::Disconnected => "DISCONNECTED",
            ConnectionPhase::Connecting => "CONNECTING",
            ConnectionPhase::Connected => "CONNECTED",
            ConnectionPhase::Degraded => "DEGRADED",
            ConnectionPhase::Reconnecting => "RECONNECTING",
            ConnectionPhase::Closed => "CLOSED",
            ConnectionPhase::Failed => "FAILED",
            ConnectionPhase::Cancelled => "CANCELLED",
        }
    }

    /// 是否终止态（`§9.4` 明列的三条）。
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            ConnectionPhase::Closed | ConnectionPhase::Failed | ConnectionPhase::Cancelled
        )
    }

    /// 该阶段下是否允许发属性读取请求。
    ///
    /// `Degraded` **允许**：降级意味着「有些属性读不到」而不是「连接不能用了」，
    /// 禁掉它会让一个 GC MBean 缺失把整个 Heap 采集也停掉——那才是把局部问题
    /// 放大成全局失效。
    #[must_use]
    pub const fn accepts_reads(self) -> bool {
        matches!(self, ConnectionPhase::Connected | ConnectionPhase::Degraded)
    }

    /// 合法迁移表（唯一事实来源；用例 [`tests::the_transition_table_is_the_only_legal_set`] 全排列点名）。
    #[must_use]
    pub const fn allowed_from(self) -> &'static [ConnectionPhase] {
        use ConnectionPhase as P;
        match self {
            // 原文主链的起点。
            P::Disconnected => &[P::Connecting, P::Failed, P::Cancelled],
            P::Connecting => &[P::Connected, P::Degraded, P::Failed, P::Cancelled],
            P::Connected => &[
                P::Degraded,
                P::Reconnecting,
                P::Closed,
                P::Failed,
                P::Cancelled,
            ],
            P::Degraded => &[
                P::Connected,
                P::Reconnecting,
                P::Closed,
                P::Failed,
                P::Cancelled,
            ],
            P::Reconnecting => &[P::Connected, P::Degraded, P::Failed, P::Cancelled],
            // 三个终止态**不可再出边**：原文把它们画在图外，且
            // `CLOSED → CONNECTING` 会让一个已结束的会话复活。
            P::Closed | P::Failed | P::Cancelled => &[],
        }
    }

    /// 迁移是否合法（自环视为非法：状态没变却记一次迁移，会掩盖一个卡住的循环）。
    ///
    /// 不是 `const fn`：derive 出来的 `PartialEq` 不是 const，而这张表的全部价值
    /// 在于「只有一处定义」——为了一个 `const` 标记把比较逻辑重写第二遍不值得。
    #[must_use]
    pub fn can_go(self, next: Self) -> bool {
        let table = self.allowed_from();
        let mut index = 0;
        while index < table.len() {
            if table[index] == next {
                return true;
            }
            index += 1;
        }
        false
    }
}

/// 一次被拒的迁移。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RejectedTransition {
    /// 当前阶段
    pub from: ConnectionPhase,
    /// 想去的阶段
    pub to: ConnectionPhase,
}

/// 非法迁移是编排错误而非数据错误 ⇒ 归 `invalid_input`。
///
/// 保留 [`RejectedTransition`] 这个结构化类型的理由：用例
/// [`tests::a_rejected_transition_names_both_ends`] 要断言的是「哪条边被拒」，
/// 一个只剩字符串的错误做不到这一点；`From` 只服务「调用方不想分型」的路径。
impl From<RejectedTransition> for JpaError {
    fn from(rejected: RejectedTransition) -> Self {
        JpaError::invalid_input(format!(
            "连接阶段 {} 不能进入 {}（§9.4 迁移表外）",
            rejected.from.label(),
            rejected.to.label()
        ))
        .with_module("jpa-collector-jmx::bridge")
    }
}

/// 连接阶段的持有者（把「谁能改状态」收进一个方法集）。
#[derive(Debug, Clone)]
pub struct ConnectionState {
    phase: ConnectionPhase,
    /// 已重连次数（`ReconnectPolicy` 的计数轴）
    attempts: u32,
    /// 最后进入的阶段变更时刻
    changed_at: Option<Timestamp>,
}

impl Default for ConnectionState {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectionState {
    /// 从 `DISCONNECTED` 起。
    #[must_use]
    pub const fn new() -> Self {
        Self {
            phase: ConnectionPhase::Disconnected,
            attempts: 0,
            changed_at: None,
        }
    }

    /// 当前阶段。
    #[must_use]
    pub const fn phase(&self) -> ConnectionPhase {
        self.phase
    }

    /// 累计重连次数。
    #[must_use]
    pub const fn attempts(&self) -> u32 {
        self.attempts
    }

    /// 进入某阶段（非法迁移即拒，不静默纠正）。
    pub fn go(&mut self, next: ConnectionPhase, at: Timestamp) -> Result<(), RejectedTransition> {
        if !self.phase.can_go(next) {
            return Err(RejectedTransition {
                from: self.phase,
                to: next,
            });
        }
        if next == ConnectionPhase::Reconnecting {
            self.attempts += 1;
        }
        self.phase = next;
        self.changed_at = Some(at);
        Ok(())
    }

    /// 最后一次阶段变更时刻。
    #[must_use]
    pub const fn changed_at(&self) -> Option<&Timestamp> {
        self.changed_at.as_ref()
    }
}

// ───────────────────────────── 两臂（JDK 21 / JDK 8）─────────────────────────────

/// 桥自持的 JDK 世代（`§15.7` 尾句：桥用的 JDK ≠ 目标 JVM 的 JDK）。
///
/// 这条分界是 POC-13 的两臂设计依据：同一份 `JmxBridge.class` 在两臂上的
/// classpath 不同（JDK 8 要 `lib/tools.jar`，9+ 靠 `jdk.attach` 模块），
/// 而**目标** JVM 可以是另一个版本。混起来写会得到「用 21 跑通了就说 8 兼容」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BridgeArm {
    /// JDK 8 世代：attach 走 `lib/tools.jar`
    PreModule {
        /// 实测 major
        major: u32,
    },
    /// JDK 9+ 世代：attach 走 `jdk.attach` 模块
    Modular {
        /// 实测 major
        major: u32,
    },
}

impl BridgeArm {
    /// 由 major 判定（8 与 9 是分界，与 `collector-core` 的 `is_pre_module_jdk` 同源）。
    #[must_use]
    pub const fn from_major(major: u32) -> Self {
        if major < 9 {
            BridgeArm::PreModule { major }
        } else {
            BridgeArm::Modular { major }
        }
    }

    /// 本臂是否需要把 `tools.jar` 拼进 classpath。
    #[must_use]
    pub const fn needs_tools_jar(self) -> bool {
        matches!(self, BridgeArm::PreModule { .. })
    }

    /// 臂标签（PoC 报告表头用）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            BridgeArm::PreModule { .. } => "JDK8_TOOLS_JAR",
            BridgeArm::Modular { .. } => "JDK9_PLUS_MODULE",
        }
    }

    /// major 原值。
    #[must_use]
    pub const fn major(self) -> u32 {
        match self {
            BridgeArm::PreModule { major } | BridgeArm::Modular { major } => major,
        }
    }
}

// ───────────────────────────── 传输层 ─────────────────────────────

/// 一问一答的桥传输（由 `collector-core::bridge` 的进程监督实现）。
pub trait BridgeTransport {
    /// 发一次请求并等响应（超时由 [`Timeouts`] 决定，实现方负责打断）。
    fn exchange(&mut self, request: &BridgeRequest) -> Result<BridgeResponse, JpaError>;
}

/// 用闭包适配（假桥的主要用法，也是「CI 无 JDK 也必须全绿」的落点）。
impl<F> BridgeTransport for F
where
    F: FnMut(&BridgeRequest) -> Result<BridgeResponse, JpaError>,
{
    fn exchange(&mut self, request: &BridgeRequest) -> Result<BridgeResponse, JpaError> {
        self(request)
    }
}

// ───────────────────────────── 一轮编排 ─────────────────────────────

/// 一个没读到快照的对象及其原因（`§13.3` 部分成功的披露面）。
///
/// 「名单」与「理由」合成一条而不是分两个 `Vec`：两个平行数组一旦长度错配，
/// 报告里就会出现「理由挂到了别的对象上」——那是比不披露更难查的假信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedObject {
    /// 本轮请求的 ObjectName（发现面拿到实例名后应替换成实例名）
    pub object_name: String,
    /// 失败原因（桥的错误码/消息或传输错误原文，不美化）
    pub reason: String,
}

/// 一轮读取的产出。
#[derive(Debug, Clone)]
pub struct Round {
    /// 本轮成功解码的快照（按 ObjectName 归键，分批读取时**合并**属性）
    pub snapshots: BTreeMap<String, AttributeSnapshot>,
    /// 本轮对每个对象**实际请求过**的属性名（分批时为累积并集）
    ///
    /// 这份清单必须有：`snapshots` 里只装得下响应带回来的属性，于是「桥回了空
    /// attributes」与「桥完整应答了」在归一器里同形，`§13.1` 要的第三类缺席（桥
    /// 没遵守请求）永远读不出来——而那是要告警实现侧的，与「JVM 没这个属性」是
    /// 两个结论。键用**响应里**的 ObjectName（通配展开后就是具体实例名），
    /// 否则按快照反查不到它自己的请求清单。
    pub requested: BTreeMap<String, Vec<String>>,
    /// 桥对每个对象自报的部分成功（`§15.5` 的 `partial` 字段原样带上）。
    ///
    /// 不与属性台账合并：那两层说的是不同基数（桥给了几项 vs 实现记了几项缺席），
    /// 取其一就会把「桥说缺 1 项、台账数出 2 项」这类不一致洗成看不见。
    pub partials: Vec<PartialNote>,
    /// 因失败/超时**没有**拿到快照的对象及原因（必须披露，不能当空快照）
    pub failures: Vec<FailedObject>,
    /// 本轮的超时后动作（无超时为空）
    pub timeouts: Vec<PostTimeout>,
    /// 桥侧保留下来的未知字段总数（`§15.5` 纪律的量化面）
    pub unknown_fields: usize,
    /// 观测时刻（同一轮内所有点共用，不用 `Timestamp::now()` 逐点取）
    pub observed_at: Timestamp,
}

impl Round {
    /// 某个对象被请求过的属性名（未请求过的对象返回空表 = 无法判定未应答）。
    ///
    /// 返回空表而不是 panic：桥若回了一个没请求过的 ObjectName，那是来源异常，
    /// 但「未应答台账」在这种情况下本来就没有事实可依据，编一份出来才是错的。
    #[must_use]
    pub fn requested_of(&self, object_name: &str) -> Vec<&str> {
        self.requested.get(object_name).map_or(Vec::new(), |names| {
            names.iter().map(String::as_str).collect()
        })
    }

    /// 是否一个对象都没读到。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.snapshots.is_empty()
    }

    /// 没读到的对象名单（`failures` 的投影，不是第二份事实）。
    #[must_use]
    pub fn missing(&self) -> Vec<&str> {
        self.failures
            .iter()
            .map(|failed| failed.object_name.as_str())
            .collect()
    }

    /// 部分成功位：应读对象数 vs 实读对象数。
    #[must_use]
    pub fn completeness(&self) -> (usize, usize) {
        (
            self.snapshots.len(),
            self.snapshots.len() + self.failures.len(),
        )
    }
}

/// 桥在一响应里自报的「部分成功」（`protocol::BridgePartial` 的上抛形状）。
///
/// 不复用 `BridgePartial` 而拷平三个数：后者带着协议版本语义（它属于那一行 JSON），
/// 而本结构是「本轮编排的一条披露」，要连请求侧的 ObjectName 一起住。
/// 自洽性不在这里存一份——`collected`/`missing` 两个数就是事实本身，
/// 再存一个由它们导出的 `bool` 就会出现「改了一个忘了另一个」的第二份事实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialNote {
    /// 请求侧的 ObjectName（通配时就是通配串）
    pub object_name: String,
    /// 桥说它取到了几项
    pub collected: u64,
    /// 桥说它少给了几项
    pub missing: u64,
    /// 桥给的原因（空串 = 桥没给，不替它美化）
    pub reason: String,
}

/// 一次编排中的失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeFault {
    /// 响应没回显同一个 `request_id`
    RequestIdMismatch {
        /// 请求侧
        expected: String,
        /// 响应侧
        observed: String,
    },
    /// 协议 major 不受支持
    UnsupportedProtocol(String),
    /// `success = false`
    Failed {
        /// 错误码（原样，不美化）
        code: String,
        /// 错误消息
        message: String,
    },
    /// 成功响应却没带 `result`
    EmptyResult,
    /// 响应字节数超过 `§8.4` 的 Maximum Response Size
    TooLarge {
        /// 实际
        observed: usize,
        /// 上限
        limit: usize,
    },
}

impl BridgeFault {
    /// 人读原因串（进 `PostTimeout.reason` 与报告的失败原因，两者同源）。
    #[must_use]
    pub fn reason(&self) -> String {
        match self {
            BridgeFault::RequestIdMismatch { expected, observed } => {
                format!("request_id 未回显：请求 {expected}，响应 {observed}")
            }
            BridgeFault::UnsupportedProtocol(declared) => {
                format!("桥声明的协议版本不受支持：{declared}")
            }
            BridgeFault::Failed { code, message } => format!("{code}: {message}"),
            BridgeFault::EmptyResult => "成功响应缺少 result 段".to_string(),
            BridgeFault::TooLarge { observed, limit } => {
                format!("响应 {observed} 字节超过上限 {limit}")
            }
        }
    }

    /// 该失败是否应触发重连判断（`§8.4` 第 5 条）。
    ///
    /// `RequestIdMismatch` 与 `UnsupportedProtocol` 不重连：前者说明桥已经
    /// 乱序或串了会话，重连同一个坏桥只会重来一次；后者是版本不匹配，
    /// 重连不会改变答案。
    #[must_use]
    pub const fn is_reconnectable(&self) -> bool {
        matches!(
            self,
            BridgeFault::Failed { .. } | BridgeFault::EmptyResult | BridgeFault::TooLarge { .. }
        )
    }

    /// 失败类型 → 统一错误（`§13.1` 的错误码语义优先于默认归类）。
    pub fn into_error(self) -> JpaError {
        if let BridgeFault::Failed { code, .. } = &self {
            // 错误码里能读出来的语义要读出来：权限失败与内部错误在报告里是两类
            // 处置（前者要用户改配置，后者要我们改代码）。
            let upper = code.to_ascii_uppercase();
            if upper.contains("PERMISSION")
                || upper.contains("SECURITY")
                || upper.contains("UNAUTHORIZED")
            {
                return JpaError::permission_denied(self.reason());
            }
            if upper.contains("TIMEOUT") || upper.contains("TIMED_OUT") {
                return JpaError::timeout(self.reason());
            }
        }
        match self {
            BridgeFault::UnsupportedProtocol(_) => JpaError::unsupported_version(self.reason()),
            BridgeFault::TooLarge { .. } | BridgeFault::EmptyResult => {
                JpaError::resource_exhausted(self.reason())
            }
            _ => JpaError::internal_failure(self.reason()),
        }
    }
}

/// 把编排失败汇入统一错误类型（`protocol::ProtocolError` 同法）。
impl From<BridgeFault> for JpaError {
    fn from(fault: BridgeFault) -> Self {
        fault.into_error().with_module("jpa-collector-jmx::bridge")
    }
}

/// 一轮里的一个请求计划（[`crate::sampling::RequestBatch`] 的自有版本）。
///
/// 为什么不直接返回 `Vec<RequestBatch<'static>>`：批次切片的存储是去重时的
/// 临时 `Vec`，把它的生命周期写成 `'static` 是假话——属性名本身确实是
/// `'static`，**切片**不是。自有 `Vec` 让「计划能活过函数」成为类型层面的事实，
/// 而分批语义仍然只有 `sampling::MergePolicy::batches` 一处。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedRequest {
    /// 目标 MBean（本轮请求使用的名字）
    pub object_name: String,
    /// 本批属性名
    pub attributes: Vec<String>,
    /// 批序号（从 0 起）
    pub index: usize,
    /// 该对象的总批数
    pub total: usize,
}

impl PlannedRequest {
    /// 是否为非末批（非末批的响应不得被当成一轮的结束）。
    #[must_use]
    pub const fn is_continuation(&self) -> bool {
        self.index + 1 < self.total
    }

    /// 属性名的 `&str` 视图（一次分配，避开写第二套切片传递）。
    #[must_use]
    pub fn attribute_names(&self) -> Vec<&str> {
        self.attributes.iter().map(String::as_str).collect()
    }

    /// 从 `MergePolicy` 的分批产出收成一个自有计划。
    fn owned(batch: crate::sampling::RequestBatch<'_>) -> Self {
        Self {
            object_name: batch.object_name.to_string(),
            attributes: batch
                .attributes
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
            index: batch.index,
            total: batch.total,
        }
    }

    /// 构造一条属性读取请求（payload 形状逐字取 `§15.5` 的消息示例）。
    ///
    /// 它是 `PlannedRequest` 而非 `JmxBridge` 的方法：造请求不需要传输层，
    /// 挂在泛型型参上会让用例要么写 `JmxBridge::<fn(..)>` 要么通不过推断。
    #[must_use]
    pub fn request(&self, request_id: impl Into<String>) -> BridgeRequest {
        let attributes = self.attribute_names();
        protocol::request(
            request_id,
            operation::READ_ATTRIBUTES,
            jpa_collector_core::json::json!({
                "object_name": &self.object_name,
                "attributes": attributes,
                // 分批信息只在非单批时带：单批带 `batch: 0/1` 会让旧桥把未知字段
                // 计成噪声，噪声数一多就看不出真正的协议漂移了。
                "batch_index": if self.total > 1 { serde_json_value(self.index) } else { jpa_collector_core::json::Value::Null },
                "batch_total": if self.total > 1 { serde_json_value(self.total) } else { jpa_collector_core::json::Value::Null },
            }),
        )
    }
}

/// JMX 桥编排器（每目标一个）。
pub struct JmxBridge<T: BridgeTransport> {
    transport: T,
    catalog: MetricCatalog,
    normalizer: Normalizer,
    merge: MergePolicy,
    timeouts: Timeouts,
    reconnect: ReconnectPolicy,
    state: ConnectionState,
    scheduler: Scheduler,
    arm: Option<BridgeArm>,
}

impl<T: BridgeTransport> JmxBridge<T> {
    /// 组装一个桥句柄（各件配置的校验在 [`Self::validate`]，构造不判失败）。
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        transport: T,
        catalog: MetricCatalog,
        normalizer: Normalizer,
        merge: MergePolicy,
        timeouts: Timeouts,
        reconnect: ReconnectPolicy,
        scheduler: Scheduler,
    ) -> Self {
        Self {
            transport,
            catalog,
            normalizer,
            merge,
            timeouts,
            reconnect,
            state: ConnectionState::new(),
            scheduler,
            arm: None,
        }
    }

    /// 校验配置（`§8.4` 四类超时的单调性 + 单次属性上限非零）。
    pub fn validate(&self) -> Result<(), JpaError> {
        self.timeouts.validate()?;
        self.merge.validate()
    }

    /// 当前连接阶段。
    #[must_use]
    pub const fn phase(&self) -> ConnectionPhase {
        self.state.phase()
    }

    /// 已探明的桥臂（未握手为 `None`）。
    #[must_use]
    pub const fn arm(&self) -> Option<BridgeArm> {
        self.arm
    }

    /// 借用规则目录（Stage 9 的报告节要按统一名反查 `MetricId`）。
    #[must_use]
    pub const fn catalog(&self) -> &MetricCatalog {
        &self.catalog
    }

    /// 借用归一化器。
    #[must_use]
    pub const fn normalizer(&self) -> &Normalizer {
        &self.normalizer
    }

    /// 借用调度器（`jpa monitor watch` 要读丢弃计数）。
    #[must_use]
    pub const fn scheduler(&self) -> &Scheduler {
        &self.scheduler
    }

    /// 可变借用调度器（一轮结束归还名额用）。
    ///
    /// 与只读的 [`Self::scheduler`] 分两条而不是一条 `impl Deref`：到期判定只能从
    /// 可变入口进，只读入口拿不到 `poll`，调用方就无法在别处悄悄推一次轮号。
    pub fn scheduler_mut(&mut self) -> &mut Scheduler {
        &mut self.scheduler
    }

    /// 一轮要发哪些请求（`§8.3` 的去重与分批在这里落地）。
    ///
    /// 每个在册对象一批；属性名取自规则表并去重。按需面不进默认轮次——
    /// `§8.1` 的「线程详细信息 按需」若被排进 5 s 轮询，`getThreadInfo` 会对
    /// 每个线程做一次对象分配，这在几百线程的 JVM 上是可观测的停顿。
    #[must_use]
    pub fn plan_round(&self, keys: &[MBeanKey]) -> Vec<PlannedRequest> {
        let mut out = Vec::new();
        for key in keys {
            let rules = self.catalog.rules_by_key(*key);
            // 方法驱动的规则（`jvm.threads.cpu.time` / `.user.time`）**不能**进属性读：
            // `ThreadMXBean` 上那是带 `long` 形参的方法而不是属性，发出去只会拿到
            // `AttributeNotFoundException`，于是台账里多一条永久 ABSENT，而真值没人读
            // （见 [`crate::metrics::is_method_backed`]）。
            let names: Vec<&'static str> = rules
                .iter()
                .filter(|rule| !crate::metrics::is_method_backed(&rule.definition.name))
                .map(|rule| rule.attribute)
                .collect();
            let deduped = self.merge.dedupe(&names);
            out.extend(
                self.merge
                    .batches(key.pattern(), &deduped)
                    .into_iter()
                    .map(PlannedRequest::owned),
            );
        }
        out
    }

    /// 握手：读 Runtime MBean 的三个身份属性并判定桥臂。
    ///
    /// 臂的判定看的是**桥自己的** JDK（`§15.7` 尾句），因此来自 `get_info`
    /// 而不是目标属性——目标 JVM 的版本进 `TargetEnvironment`，两者不同名。
    pub fn handshake(&mut self, now: Timestamp) -> Result<BridgeInfo, JpaError> {
        self.state
            .go(ConnectionPhase::Connecting, now.clone())
            .map_err(|rejected| {
                JpaError::invalid_input(format!(
                    "连接阶段 {} 不能进入 {}：握手被拒",
                    rejected.from.label(),
                    rejected.to.label()
                ))
            })?;
        let mut request = protocol::request(
            "handshake",
            operation::GET_INFO,
            jpa_collector_core::json::json!({}),
        );
        request.options.timeout_ms = Some(self.timeouts.connect.as_millis().max(0) as u64);
        let response = self.transport.exchange(&request)?;
        let result = Self::gate(&request, &response)?;
        let info = BridgeInfo::parse(&result)?;
        self.arm = Some(BridgeArm::from_major(info.bridge_major));
        self.state.go(ConnectionPhase::Connected, now)?;
        Ok(info)
    }

    /// MBean 发现（`§15.3` 第 3 条）：桥回它**实际能看到**的 ObjectName 列表。
    ///
    /// 这条的存在是为了让「九个 MBean 全在位」成为可核对的事实而不是假设：
    /// 缺一个 GC MBean 与那个 MBean 的属性读不到，在报告里必须是两行。
    pub fn discover(&mut self, request_id: &str) -> Result<Vec<String>, JpaError> {
        let request = protocol::request(
            request_id,
            operation::LIST_MBEANS,
            jpa_collector_core::json::json!({}),
        );
        let response = self.transport.exchange(&request)?;
        let result = Self::gate(&request, &response)?;
        Ok(result
            .get("object_names")
            .and_then(jpa_collector_core::json::Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(jpa_collector_core::json::Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default())
    }

    /// 线程详情（`§3.7` 状态计数与每线程 CPU 的唯一来源）。
    ///
    /// 三点必须写明：
    ///
    /// 1. 这是 `§15.3` 十条职责**之外**的操作（属性读不含接口方法调用），计划要求的
    ///    「`ThreadMXBean` 状态计数」与「每线程 CPU」只能由它产出（偏差 D-137）；
    /// 2. 与 [`Self::discover`] 一样**不动在途名额**：名额按 `§8.1` 的组占用与归还，
    ///    在这里再占一次就是「归还多于占用」；
    /// 3. 本函数**不解码**行内容（那是 `metrics::thread_detail_of`），只保证往返与
    ///    契约门。超时取 [`Timeouts::operation`] 而不是 `read`：一次 `read_thread_info`
    ///    在桥侧是 `getThreadInfo` + 逐线程两次 invoke，上千线程时远超单属性 5 s。
    pub fn thread_detail(
        &mut self,
        request_id: &str,
        max_threads: usize,
        max_depth: usize,
        cpu_time: bool,
    ) -> Result<jpa_collector_core::json::Value, JpaError> {
        if !self.state.phase().accepts_reads() {
            return Err(JpaError::invalid_input(format!(
                "连接阶段 {} 不接受线程详情请求",
                self.state.phase().label()
            )));
        }
        let mut request = protocol::request(
            request_id,
            operation::READ_THREAD_INFO,
            jpa_collector_core::json::json!({
                "max_threads": max_threads,
                "max_depth": max_depth,
                "thread_cpu_time": cpu_time,
            }),
        );
        request.options.timeout_ms = Some(self.timeouts.operation.as_millis().max(0) as u64);
        let response = self.transport.exchange(&request)?;
        Ok(Self::gate(&request, &response)?)
    }

    /// 执行一轮读取。
    ///
    /// 单个对象失败**不影响**其它对象（`§13.3` 部分成功），但失败对象必进
    /// `missing`；全失败时阶段转 `Degraded` 还是 `Failed` 由调用方按
    /// `§9.4` 决定，本函数不擅自改连接状态以外的语义。
    ///
    /// 本函数**不动在途名额**：名额由 `Scheduler::plan` 按组占用，也就必须按组
    /// 归还——一个组在这里会展开成多批请求，在批循环里 `complete()` 就是「归还
    /// 多于占用」（首轮落码如此，闸门因此长期读成 0）。归还是调用方一轮收尾时的
    /// `Scheduler::release_round(due.len())`，失败路径同样要还。
    pub fn read_round(
        &mut self,
        keys: &[MBeanKey],
        round: u64,
        now: Timestamp,
    ) -> Result<Round, JpaError> {
        if !self.state.phase().accepts_reads() {
            return Err(JpaError::invalid_input(format!(
                "连接阶段 {} 不接受读取请求",
                self.state.phase().label()
            )));
        }
        let mut snapshots: BTreeMap<String, AttributeSnapshot> = BTreeMap::new();
        let mut requested: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut partials = Vec::new();
        let mut failures = Vec::new();
        let mut timeouts = Vec::new();
        let mut unknown_fields = 0_usize;
        for batch in self.plan_round(keys) {
            let request = batch.request(format!("{}-{}", batch.object_name, round));
            let failed = |reason: String, failures: &mut Vec<FailedObject>| {
                failures.push(FailedObject {
                    object_name: batch.object_name.clone(),
                    reason,
                });
            };
            match self.transport.exchange(&request) {
                Ok(response) => match Self::gate(&request, &response) {
                    Ok(result) => {
                        // 桥自报的部分成功必须原样披露：它说的是「桥少给了几项」，
                        // 与属性台账（实现侧数出来的）是两个基数，合并就互相顶了。
                        if let Some(partial) = &response.partial {
                            partials.push(PartialNote {
                                object_name: batch.object_name.clone(),
                                collected: partial.collected,
                                missing: partial.missing,
                                reason: partial.reason.clone().unwrap_or_default(),
                            });
                        }
                        match AttributeSnapshot::decode_many(&result, now.clone()) {
                            // 通配名一个实例都没匹配到：这是环境事实（该 JVM 没有这一
                            // 族的实例），但不能当成「读到了空快照」——后者会被
                            // 下面的归一化当作「无缺口」而静默过去。
                            Ok(decoded) if decoded.is_empty() => failed(
                                "通配名未匹配任何 MBean 实例（该 JVM 没有这一族的实例，不是读取失败）"
                                    .to_owned(),
                                &mut failures,
                            ),
                            Ok(decoded) => for snapshot in decoded {
                                // 未知字段计数在 `AttributeSnapshot::decode` 里已经算好了，
                                // 这里只累加——再数一遍就是第二份事实。
                                unknown_fields += snapshot.unknown_fields;
                                // 本轮对该实例确实请求过哪些属性名。键用**响应里的**
                                // ObjectName（通配展开后是具体实例名），`absorb` 才能
                                // 按快照查到它自己的请求清单。
                                let object_name = snapshot.object_name.clone();
                                let entry = requested.entry(object_name.clone()).or_default();
                                for name in &batch.attributes {
                                    if !entry.contains(name) {
                                        entry.push(name.clone());
                                    }
                                }
                                // 分批读取必须**合并**而不是覆盖：`MergePolicy` 把一个对象
                                // 拆成多批，正是因为单次批量读有属性数上限；直接 `insert`
                                // 会把前面几批读到的值全部丢掉，剩下的形状读起来像
                                // 「这台 JVM 只有最后一批那些属性」（比丢数据更难查）。
                                match snapshots.get_mut(&object_name) {
                                    Some(existing) => {
                                        existing.unknown_fields = existing
                                            .unknown_fields
                                            .saturating_add(snapshot.unknown_fields);
                                        for (attribute, reading) in snapshot.readings {
                                            existing.record(attribute, reading);
                                        }
                                    }
                                    None => {
                                        snapshots.insert(object_name, snapshot);
                                    }
                                }
                            },
                            Err(err) => failed(err.to_string(), &mut failures),
                        }
                    }
                    Err(fault) => {
                        // 不可重连的故障（乱序 / 版本不匹配）不产退避时刻：
                        // 一个「稍后再试」的时间戳会被读成还能救。
                        let reason = fault.reason();
                        if fault.is_reconnectable() {
                            timeouts.push(PostTimeout::new(
                                reason.clone(),
                                now.clone(),
                                self.reconnect,
                                self.state.attempts().max(1),
                            ));
                        }
                        failed(reason, &mut failures);
                    }
                },
                Err(err) => {
                    // 传输层报错走 `§8.4` 的五条超时后动作，旧值不回收。
                    let reason = err.to_string();
                    timeouts.push(PostTimeout::new(
                        reason.clone(),
                        now.clone(),
                        self.reconnect,
                        self.state.attempts().max(1),
                    ));
                    failed(reason, &mut failures);
                }
            }
        }
        Ok(Round {
            snapshots,
            requested,
            partials,
            failures,
            timeouts,
            unknown_fields,
            observed_at: now,
        })
    }

    /// 响应契约校验（`§15.5` 八字段 + `protocol` 的护栏）。
    fn gate(
        request: &BridgeRequest,
        response: &BridgeResponse,
    ) -> Result<jpa_collector_core::json::Value, BridgeFault> {
        if response.request_id != request.request_id {
            return Err(BridgeFault::RequestIdMismatch {
                expected: request.request_id.clone(),
                observed: response.request_id.clone(),
            });
        }
        if !protocol::major_supported(&response.protocol_version) {
            return Err(BridgeFault::UnsupportedProtocol(
                response.protocol_version.clone(),
            ));
        }
        // 「没成功却带 partial」是语义矛盾，出现即判错而不是当部分失败。
        if response.is_contradictory() {
            return Err(BridgeFault::Failed {
                code: "CONTRADICTORY_PARTIAL".to_string(),
                message: "success=false 同时携带 partial".to_string(),
            });
        }
        if !response.success {
            return Err(BridgeFault::Failed {
                code: response.error_code.clone().unwrap_or_default(),
                message: response.error_message.clone().unwrap_or_default(),
            });
        }
        response.result.clone().ok_or(BridgeFault::EmptyResult)
    }

    /// 按响应契约校验一个已解好的帧（供流式实现复用；与 [`Self::gate`] 同一套判点）。
    pub fn gate_frame(frame: Frame) -> Result<jpa_collector_core::json::Value, BridgeFault> {
        match frame {
            Frame::Response(response) => {
                let request = protocol::request(
                    &response.request_id,
                    "",
                    jpa_collector_core::json::Value::Null,
                );
                Self::gate(&request, &response)
            }
            Frame::Heartbeat(heartbeat) => Err(BridgeFault::Failed {
                code: "UNEXPECTED_HEARTBEAT".to_string(),
                message: format!("等待响应时收到心跳 seq={}", heartbeat.seq),
            }),
            Frame::Request(request) => Err(BridgeFault::Failed {
                code: "UNEXPECTED_REQUEST".to_string(),
                message: format!("桥反向发起请求：{}", request.operation),
            }),
        }
    }

    /// 记录一次失败并推进重连判断（`§8.4` 第 4、5 条）。
    pub fn note_failure(&mut self, now: Timestamp) -> Result<PostTimeout, JpaError> {
        let attempt = self.state.attempts() + 1;
        // 先问策略要不要重连，再决定迁移到哪一态：`allows = false` 时进 FAILED
        // 而不是 RECONNECTING，否则一个已放弃的连接会永远停在「重连中」。
        if self.reconnect.allows(attempt) {
            self.state.go(ConnectionPhase::Reconnecting, now.clone())?;
        } else {
            self.state.go(ConnectionPhase::Failed, now.clone())?;
        }
        Ok(PostTimeout::new(
            "READ_FAILURE",
            now,
            self.reconnect,
            attempt,
        ))
    }

    /// 成功一轮后复位重连计数并回到 `CONNECTED`（`§9.4` 的 RECONNECTING→CONNECTED）。
    pub fn note_success(&mut self, now: Timestamp) -> Result<(), JpaError> {
        match self.state.phase() {
            ConnectionPhase::Connected => Ok(()),
            _ => self
                .state
                .go(ConnectionPhase::Connected, now)
                .map_err(Into::into),
        }
    }

    /// 降级：连接还在但有属性读不到（`§9.4` 的 DEGRADED）。
    pub fn note_degraded(&mut self, now: Timestamp) -> Result<(), JpaError> {
        match self.state.phase() {
            ConnectionPhase::Degraded => Ok(()),
            _ => self
                .state
                .go(ConnectionPhase::Degraded, now)
                .map_err(Into::into),
        }
    }

    /// 用本桥的目录与归一器把一份快照变成点（`adapter` 侧唯一的归一入口）。
    ///
    /// 为什么是桥的方法而不是 adapter 里直接 `bridge.catalog().rules_for(...)`：
    /// 目录与归一器必须**成对使用**——`MetricId` 由目录发号，而 `provenance.source`
    /// 由归一器拼装。把它们暴露成两个 getter 就让调用方有机会把 A 对象的规则配
    /// B 对象的归一器用，那产的是「能过所有断言但编号错位」的点（R-17 族）。
    ///
    /// `requested` 是本轮对该对象实际请求过的属性名（`Round::requested_of`）。
    /// `Normalizer::normalize` 只能看见响应里有的东西，「请求了却根本没回」这一类
    /// 必须拿请求清单来比，否则未应答台账永远是空的（而空台账会被读成「桥很规矩」）。
    pub fn normalize_snapshot(
        &self,
        snapshot: &AttributeSnapshot,
        requested: &[&str],
    ) -> Normalized {
        let rules = self.catalog.rules_for(&snapshot.object_name);
        let mut normalized = self.normalizer.normalize(snapshot, rules);
        normalized.unanswered = snapshot
            .not_answered(requested)
            .into_iter()
            .map(str::to_owned)
            .collect();
        normalized
    }

    /// 关闭：发 `shutdown` 再落终止态。发失败也要落态——否则 Drop 侧会以为
    /// 桥还活着并继续回收它的句柄。
    pub fn close(&mut self, request_id: &str, now: Timestamp) -> Result<(), JpaError> {
        let request = protocol::request(
            request_id,
            operation::SHUTDOWN,
            jpa_collector_core::json::json!({}),
        );
        let outcome = self.transport.exchange(&request);
        // 先落态再看桥的错误：`?` 放在前面会让「桥不应答」把终止态卡住。
        self.state.go(ConnectionPhase::Closed, now)?;
        outcome.map(|_| ())
    }

    /// 取消：不落 `Closed` 而落 `Cancelled`（两者在报告里是两件事：
    /// 「采完了」与「用户不要了」）。
    pub fn cancel(&mut self, now: Timestamp) -> Result<(), JpaError> {
        self.state
            .go(ConnectionPhase::Cancelled, now)
            .map_err(Into::into)
    }
}

/// 把 `usize` 转成 JSON 数字（批号要带类型走线）。
fn serde_json_value(value: usize) -> jpa_collector_core::json::Value {
    jpa_collector_core::json::Value::from(value as u64)
}

// ───────────────────────────── 握手信息 ─────────────────────────────

/// `get_info` 的返回（`§15.7` 的六项产品能力里，本模块只吃前三项）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeInfo {
    /// 桥自己的 JDK major（决定臂）
    pub bridge_major: u32,
    /// 桥版本（进 `CollectionMetadata.bridge_version`）
    pub bridge_version: String,
    /// 协议版本（进 `CollectionMetadata.bridge_protocol_version`）
    pub protocol_version: String,
    /// 目标 JVM 版本串（进 `TargetEnvironment.jvm_version`）
    pub target_jvm_version: String,
    /// 目标 PID（观测值，非身份）
    pub target_pid: u32,
    /// 目标 JVM 启动时刻（毫秒，二次身份校验的分量之一）
    pub target_started_at_ms: i64,
}

impl BridgeInfo {
    /// 从 `result` 解析。缺任一字段即报错而**不填默认值**：一个编造的
    /// `bridge_version = "unknown"` 会被写进库，之后再没人能区分「桥没告诉
    /// 我们版本」与「桥的版本就是 unknown」。
    pub fn parse(result: &jpa_collector_core::json::Value) -> Result<Self, JpaError> {
        let text = |key: &str| -> Result<String, JpaError> {
            result
                .get(key)
                .and_then(jpa_collector_core::json::Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| {
                    JpaError::corrupted_data(format!("get_info 缺字段 {key}：不填默认值"))
                })
        };
        let number = |key: &str| -> Result<i64, JpaError> {
            result
                .get(key)
                .and_then(jpa_collector_core::json::Value::as_i64)
                .ok_or_else(|| {
                    JpaError::corrupted_data(format!("get_info 缺字段 {key} 或不是整数"))
                })
        };
        Ok(Self {
            bridge_major: u32::try_from(number("bridge_major")?)
                .map_err(|_| JpaError::corrupted_data("get_info 的 bridge_major 超出 u32"))?,
            bridge_version: text("bridge_version")?,
            protocol_version: text("protocol_version")?,
            target_jvm_version: text("target_jvm_version")?,
            target_pid: u32::try_from(number("target_pid")?).map_err(|_| {
                JpaError::corrupted_data("get_info 的 target_pid 超出 u32（负数或过大）")
            })?,
            target_started_at_ms: number("target_started_at_ms")?,
        })
    }
}

// ─────────────────────────────── 用例 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_collector_core::json::json;
    use jpa_kernel::Duration;

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_unix_millis(millis)
    }

    /// 一个只回固定响应的假桥。
    fn scripted(
        response: BridgeResponse,
    ) -> impl FnMut(&BridgeRequest) -> Result<BridgeResponse, JpaError> {
        let mut once = Some(response);
        move |_request: &BridgeRequest| {
            once.take()
                .map(Ok)
                .unwrap_or_else(|| Err(JpaError::timeout("假桥只应答一次")))
        }
    }

    fn ok_with(request_id: &str, result: jpa_collector_core::json::Value) -> BridgeResponse {
        let request = protocol::request(request_id, operation::READ_ATTRIBUTES, json!({}));
        protocol::ok_response(&request, result)
    }

    /// `§9.4` 的迁移表必须把 8×8 全排列点名：合法子集逐个列出，其余全拒。
    ///
    /// 用 `unreachable!()` 或 `todo!()` 兜底等于没建表——所以这里把六十四格
    /// 全部算出来比对，而不是只测几条正例（PD-25 族纪律）。
    #[test]
    fn the_transition_table_is_the_only_legal_set() {
        let legal: &[(ConnectionPhase, ConnectionPhase)] = &[
            (ConnectionPhase::Disconnected, ConnectionPhase::Connecting),
            (ConnectionPhase::Disconnected, ConnectionPhase::Failed),
            (ConnectionPhase::Disconnected, ConnectionPhase::Cancelled),
            (ConnectionPhase::Connecting, ConnectionPhase::Connected),
            (ConnectionPhase::Connecting, ConnectionPhase::Degraded),
            (ConnectionPhase::Connecting, ConnectionPhase::Failed),
            (ConnectionPhase::Connecting, ConnectionPhase::Cancelled),
            (ConnectionPhase::Connected, ConnectionPhase::Degraded),
            (ConnectionPhase::Connected, ConnectionPhase::Reconnecting),
            (ConnectionPhase::Connected, ConnectionPhase::Closed),
            (ConnectionPhase::Connected, ConnectionPhase::Failed),
            (ConnectionPhase::Connected, ConnectionPhase::Cancelled),
            (ConnectionPhase::Degraded, ConnectionPhase::Connected),
            (ConnectionPhase::Degraded, ConnectionPhase::Reconnecting),
            (ConnectionPhase::Degraded, ConnectionPhase::Closed),
            (ConnectionPhase::Degraded, ConnectionPhase::Failed),
            (ConnectionPhase::Degraded, ConnectionPhase::Cancelled),
            (ConnectionPhase::Reconnecting, ConnectionPhase::Connected),
            (ConnectionPhase::Reconnecting, ConnectionPhase::Degraded),
            (ConnectionPhase::Reconnecting, ConnectionPhase::Failed),
            (ConnectionPhase::Reconnecting, ConnectionPhase::Cancelled),
        ];
        for from in ConnectionPhase::ALL {
            for to in ConnectionPhase::ALL {
                let expected = legal.contains(&(from, to));
                assert_eq!(
                    from.can_go(to),
                    expected,
                    "{} → {} 的合法性与表不符",
                    from.label(),
                    to.label()
                );
            }
        }
        // 三个终止态必须真的没有出边（复活已结束的会话是最坏的一种失效）。
        for terminal in [
            ConnectionPhase::Closed,
            ConnectionPhase::Failed,
            ConnectionPhase::Cancelled,
        ] {
            assert!(terminal.is_terminal());
            assert!(terminal.allowed_from().is_empty());
            assert!(!terminal.accepts_reads());
        }
    }

    /// `§9.4` 原文主链能一路走通。
    #[test]
    fn the_section_9_4_main_chain_walks() {
        let mut state = ConnectionState::new();
        let chain = [
            ConnectionPhase::Connecting,
            ConnectionPhase::Connected,
            ConnectionPhase::Degraded,
            ConnectionPhase::Reconnecting,
            ConnectionPhase::Connected,
            ConnectionPhase::Closed,
        ];
        for (index, phase) in chain.iter().enumerate() {
            state
                .go(*phase, at(index as i64))
                .unwrap_or_else(|rejected| {
                    panic!(
                        "主链第 {index} 步 {} → {} 被拒",
                        rejected.from.label(),
                        rejected.to.label()
                    )
                });
        }
        assert_eq!(state.phase(), ConnectionPhase::Closed);
        assert_eq!(state.attempts(), 1, "只经过一次 RECONNECTING");
    }

    /// 重连计数只在进 RECONNECTING 时加，不在别处漂。
    #[test]
    fn reconnect_attempts_only_count_the_reconnecting_edge() {
        let mut state = ConnectionState::new();
        state.go(ConnectionPhase::Connecting, at(0)).unwrap();
        state.go(ConnectionPhase::Connected, at(1)).unwrap();
        state.go(ConnectionPhase::Degraded, at(2)).unwrap();
        state.go(ConnectionPhase::Connected, at(3)).unwrap();
        assert_eq!(state.attempts(), 0, "降级又恢复不是重连");
        state.go(ConnectionPhase::Reconnecting, at(4)).unwrap();
        assert_eq!(state.attempts(), 1);
    }

    /// 被拒的迁移必须报出两端，而不是只说「非法状态」。
    #[test]
    fn a_rejected_transition_names_both_ends() {
        let mut state = ConnectionState::new();
        // 未连接直接读属性：CONNECTED 不在 DISCONNECTED 的出边里。
        let rejected = state
            .go(ConnectionPhase::Connected, at(0))
            .expect_err("跳过 CONNECTING 必须被拒");
        assert_eq!(
            rejected,
            RejectedTransition {
                from: ConnectionPhase::Disconnected,
                to: ConnectionPhase::Connected,
            }
        );
        assert_eq!(
            state.phase(),
            ConnectionPhase::Disconnected,
            "被拒后状态不得动"
        );
    }

    /// 臂的分界是 8/9，且只影响 classpath 组装。
    #[test]
    fn the_arm_split_is_major_nine_not_the_target() {
        assert_eq!(BridgeArm::from_major(8), BridgeArm::PreModule { major: 8 });
        assert_eq!(BridgeArm::from_major(21), BridgeArm::Modular { major: 21 });
        assert!(BridgeArm::from_major(8).needs_tools_jar());
        assert!(!BridgeArm::from_major(9).needs_tools_jar());
        assert_eq!(BridgeArm::from_major(11).label(), "JDK9_PLUS_MODULE");
        assert_eq!(BridgeArm::from_major(8).major(), 8);
    }

    /// 请求行的 payload 形状必须与 `§15.5` 的消息示例逐字一致。
    #[test]
    fn the_request_payload_matches_the_spec_example() {
        let batch = PlannedRequest {
            object_name: "java.lang:type=Memory".to_string(),
            attributes: vec![
                "HeapMemoryUsage".to_string(),
                "NonHeapMemoryUsage".to_string(),
            ],
            index: 0,
            total: 1,
        };
        let request = batch.request("req-001");
        assert_eq!(request.operation, operation::READ_ATTRIBUTES);
        assert_eq!(request.protocol_version, protocol::PROTOCOL_VERSION);
        assert_eq!(request.request_id, "req-001");
        assert_eq!(
            request.payload["object_name"].as_str(),
            Some("java.lang:type=Memory")
        );
        assert_eq!(
            request.payload["attributes"].as_array().map(Vec::len),
            Some(2)
        );
        // 单批不带批号（避免把未知字段计数灌成噪声）。
        assert!(request.payload["batch_index"].is_null());
        assert!(request.payload["batch_total"].is_null());
    }

    /// 分批时必须带上批号，且末批可判收齐。
    #[test]
    fn a_continuation_batch_declares_its_position() {
        let batch = PlannedRequest {
            object_name: "java.lang:type=Threading".to_string(),
            attributes: vec!["ThreadCount".to_string()],
            index: 0,
            total: 3,
        };
        assert!(batch.is_continuation(), "0/3 不是末批");
        let request = batch.request("req-002");
        assert_eq!(request.payload["batch_index"].as_u64(), Some(0));
        assert_eq!(request.payload["batch_total"].as_u64(), Some(3));
    }

    /// `request_id` 不回显 ⇒ 判错，而不是「大概是对的那个」。
    #[test]
    fn a_mismatched_request_id_is_refused() {
        let request = protocol::request("mine", operation::PING, json!({}));
        let response = ok_with(
            "someone-elses",
            json!({"object_name": "x", "attributes": {}}),
        );
        assert_eq!(
            JmxBridge::<fn(&BridgeRequest) -> Result<BridgeResponse, JpaError>>::gate(
                &request, &response
            ),
            Err(BridgeFault::RequestIdMismatch {
                expected: "mine".to_string(),
                observed: "someone-elses".to_string(),
            })
        );
    }

    /// 不受支持的协议 major 立即拒（重连不会改变答案）。
    #[test]
    fn an_unsupported_protocol_major_is_not_reconnectable() {
        let request = protocol::request("r", operation::PING, json!({}));
        let mut response = ok_with("r", json!({}));
        response.protocol_version = "2.0".to_string();
        let fault = JmxBridge::<fn(&BridgeRequest) -> Result<BridgeResponse, JpaError>>::gate(
            &request, &response,
        )
        .expect_err("major 2 不在支持范围");
        assert_eq!(fault, BridgeFault::UnsupportedProtocol("2.0".to_string()));
        assert!(!fault.is_reconnectable());
    }

    /// 失败响应必须同时给出码与消息才算可行动。
    #[test]
    fn a_failure_keeps_the_code_and_the_message() {
        let request = protocol::request("r", operation::PING, json!({}));
        let response = protocol::error_response(
            &request,
            "MBeanNotFound",
            "java.lang:type=GarbageCollector,name=G1",
        );
        let fault = JmxBridge::<fn(&BridgeRequest) -> Result<BridgeResponse, JpaError>>::gate(
            &request, &response,
        )
        .expect_err("失败响应不得当成功");
        assert_eq!(
            fault,
            BridgeFault::Failed {
                code: "MBeanNotFound".to_string(),
                message: "java.lang:type=GarbageCollector,name=G1".to_string(),
            }
        );
        assert!(fault.is_reconnectable(), "对象找不到属于可重试面");
        assert!(response.is_actionable_failure());
        // 只有码没有消息 ⇒ 不可行动，测试把它显式区分出来。
        let mute = protocol::error_response(&request, "IO_ERROR", "");
        assert!(!mute.is_actionable_failure());
    }

    /// `success=false` 却带 `partial` 是语义矛盾，判错而不是当部分成功。
    #[test]
    fn a_contradictory_partial_is_never_read_as_partial_success() {
        let request = protocol::request("r", operation::PING, json!({}));
        let mut response = protocol::error_response(&request, "TIMEOUT", "read timed out");
        response.partial = Some(protocol::BridgePartial {
            collected: 3,
            missing: 1,
            reason: None,
        });
        assert!(response.is_contradictory());
        assert_eq!(
            JmxBridge::<fn(&BridgeRequest) -> Result<BridgeResponse, JpaError>>::gate(
                &request, &response
            ),
            Err(BridgeFault::Failed {
                code: "CONTRADICTORY_PARTIAL".to_string(),
                message: "success=false 同时携带 partial".to_string(),
            })
        );
    }

    /// 成功却没带 result ⇒ 不是「空结果」而是契约违约。
    #[test]
    fn a_success_without_result_is_not_an_empty_round() {
        let request = protocol::request("r", operation::PING, json!({}));
        let mut response = protocol::ok_response(&request, json!({}));
        response.result = None;
        assert_eq!(
            JmxBridge::<fn(&BridgeRequest) -> Result<BridgeResponse, JpaError>>::gate(
                &request, &response
            ),
            Err(BridgeFault::EmptyResult)
        );
    }

    /// `get_info` 缺字段即报错，绝不填 `unknown` 之类的假值。
    #[test]
    fn the_handshake_refuses_invented_defaults() {
        let complete = json!({
            "bridge_major": 21,
            "bridge_version": "0.5.0",
            "protocol_version": protocol::PROTOCOL_VERSION,
            "target_jvm_version": "21.0.13+11",
            "target_pid": 4242,
            "target_started_at_ms": 1_700_000_000_000_i64
        });
        let info = BridgeInfo::parse(&complete).expect("完整信息可解");
        assert_eq!(info.bridge_major, 21);
        assert_eq!(info.target_pid, 4242);
        assert_eq!(info.target_started_at_ms, 1_700_000_000_000);
        // 逐字段删一遍，每个都必须被拒。
        for key in [
            "bridge_major",
            "bridge_version",
            "protocol_version",
            "target_jvm_version",
            "target_pid",
            "target_started_at_ms",
        ] {
            let mut partial = complete.clone();
            partial.as_object_mut().expect("object").remove(key);
            assert!(
                BridgeInfo::parse(&partial).is_err(),
                "缺 {key} 必须报错而不是给默认值"
            );
        }
        // 负 PID 也不接受（u32 转换失败）。
        let mut negative = complete.clone();
        negative["target_pid"] = json!(-1);
        assert!(BridgeInfo::parse(&negative).is_err());
    }

    /// 未握手就发读取 ⇒ 明确拒，而不是拿一个空轮次冒充采到了。
    #[test]
    fn reading_before_the_handshake_is_refused() {
        let response = ok_with("x", json!({"object_name": "x", "attributes": {}}));
        let mut bridge = fresh_bridge(move |_request| Ok(response.clone()));
        let err = bridge
            .read_round(&[MBeanKey::Memory], 1, at(0))
            .expect_err("DISCONNECTED 不接受读取");
        assert!(
            err.to_string().contains("DISCONNECTED"),
            "原因串要点名阶段：{err}"
        );
    }

    /// 一轮里单个对象失败不影响其它对象，但失败对象必须进 `missing`。
    #[test]
    fn one_failing_object_does_not_poison_the_round() {
        let good = json!({
            "object_name": "java.lang:type=Memory",
            "attributes": {
                "HeapMemoryUsage": {"state": "value", "value": {"init": 1, "used": 2, "committed": 3, "max": 4}}
            }
        });
        let transport = move |request: &BridgeRequest| -> Result<BridgeResponse, JpaError> {
            if request
                .payload
                .get("object_name")
                .and_then(jpa_collector_core::json::Value::as_str)
                == Some("java.lang:type=Memory")
            {
                Ok(ok_with(&request.request_id, good.clone()))
            } else {
                Ok(protocol::error_response(
                    request,
                    "MBeanNotFound",
                    "no such mbean",
                ))
            }
        };
        let mut bridge = fresh_bridge(transport);
        // 先握手到 CONNECTED。
        bridge.state.go(ConnectionPhase::Connecting, at(0)).unwrap();
        bridge.state.go(ConnectionPhase::Connected, at(0)).unwrap();
        let round = bridge
            .read_round(
                &[MBeanKey::Memory, MBeanKey::GarbageCollector],
                1,
                at(1_000),
            )
            .expect("编排本身不失败");
        assert!(round.snapshots.contains_key("java.lang:type=Memory"));
        assert_eq!(
            round.missing(),
            vec!["java.lang:type=GarbageCollector,name=*"]
        );
        assert_eq!(round.completeness(), (1, 2));
        // 失败理由必须随名单一起留下：只有名字没理由的部分成功不可行动。
        assert!(
            round
                .failures
                .iter()
                .any(|failed| failed.reason.contains("MBeanNotFound")),
            "桥的错误码不得被吞掉：{:?}",
            round.failures
        );
        assert_eq!(round.observed_at, at(1_000), "同一轮共用一个观测时刻");
    }

    /// 传输层报错 ⇒ 走 `§8.4` 的五条超时后动作，且不回收旧值。
    #[test]
    fn a_transport_error_produces_the_post_timeout_actions() {
        let transport = |_request: &BridgeRequest| -> Result<BridgeResponse, JpaError> {
            Err(JpaError::timeout("READ_TIMEOUT after 5000ms"))
        };
        let mut bridge = fresh_bridge(transport);
        bridge.state.go(ConnectionPhase::Connecting, at(0)).unwrap();
        bridge.state.go(ConnectionPhase::Connected, at(0)).unwrap();
        let round = bridge
            .read_round(&[MBeanKey::Memory], 1, at(1_000))
            .expect("一轮超时不是编排失败");
        assert!(round.snapshots.is_empty());
        assert_eq!(round.timeouts.len(), 1);
        let action = &round.timeouts[0];
        assert!(action.marked_failed);
        assert!(!action.recycled_stale_value, "旧值不得冒充新值");
        assert!(
            action.reason.contains("READ_TIMEOUT"),
            "原因要原样保留：{}",
            action.reason
        );
        assert!(action.reconnect, "默认策略允许首轮重连");
        assert_eq!(round.failures.len(), 1, "没读到的对象必须披露");
    }

    /// 重连次数用尽后连接落 FAILED，且不再有退避时刻。
    #[test]
    fn exhausting_reconnects_lands_on_failed_not_reconnecting() {
        let transport = |_request: &BridgeRequest| -> Result<BridgeResponse, JpaError> {
            Err(JpaError::timeout("READ_TIMEOUT"))
        };
        let mut bridge = fresh_bridge(transport);
        bridge.state.go(ConnectionPhase::Connecting, at(0)).unwrap();
        bridge.state.go(ConnectionPhase::Connected, at(0)).unwrap();
        bridge.reconnect = ReconnectPolicy::Bounded {
            max_attempts: 1,
            initial: Duration::from_nanos(1_000_000_000),
            cap: Duration::from_nanos(1_000_000_000),
        };
        let first = bridge
            .note_failure(at(1))
            .expect("首次失败可进 RECONNECTING");
        assert!(first.reconnect);
        assert_eq!(bridge.phase(), ConnectionPhase::Reconnecting);
        // 第二次：策略已用尽 ⇒ 落 FAILED 而不是继续 RECONNECTING。
        bridge.state.go(ConnectionPhase::Degraded, at(2)).unwrap();
        let second = bridge.note_failure(at(3)).expect("放弃也要能落态");
        assert!(!second.reconnect);
        assert!(second.retry_after.is_none());
        assert_eq!(bridge.phase(), ConnectionPhase::Failed);
        // 终态之后不得再读（复活检查）。
        assert!(!bridge.phase().accepts_reads());
    }

    /// 取消与关闭是两个不同的终止态。
    #[test]
    fn cancel_and_close_are_different_endings() {
        let transport = |_request: &BridgeRequest| -> Result<BridgeResponse, JpaError> {
            Ok(ok_with(
                "ignored",
                json!({"object_name": "x", "attributes": {}}),
            ))
        };
        let mut bridge = fresh_bridge(transport);
        bridge.state.go(ConnectionPhase::Connecting, at(0)).unwrap();
        bridge.state.go(ConnectionPhase::Connected, at(1)).unwrap();
        bridge.cancel(at(2)).expect("已连接可取消");
        assert_eq!(bridge.phase(), ConnectionPhase::Cancelled);
        // 已取消再关闭必须被拒（CLOSED 不在 CANCELLED 的出边里）。
        assert!(bridge.state.go(ConnectionPhase::Closed, at(3)).is_err());
    }

    /// `close` 即使桥侧报错也必须落 CLOSED：否则 Drop 会以为桥还在。
    #[test]
    fn close_lands_on_closed_even_when_the_bridge_does_not_answer() {
        let transport = |_request: &BridgeRequest| -> Result<BridgeResponse, JpaError> {
            Err(JpaError::timeout("bridge did not answer shutdown"))
        };
        let mut bridge = fresh_bridge(transport);
        bridge.state.go(ConnectionPhase::Connecting, at(0)).unwrap();
        bridge.state.go(ConnectionPhase::Connected, at(0)).unwrap();
        let err = bridge
            .close("close-1", at(1))
            .expect_err("桥的错误要能看见");
        assert!(
            err.to_string().contains("shutdown"),
            "错误本身不得被吞掉：{err}"
        );
        assert_eq!(
            bridge.phase(),
            ConnectionPhase::Closed,
            "落态不受桥是否应答影响"
        );
    }

    /// 一轮计划的属性名必须全部来自规则表且已去重（`§8.3` 第 2 条）。
    #[test]
    fn the_round_plan_only_contains_registered_attributes() {
        let transport = scripted(ok_with("x", json!({})));
        let bridge = fresh_bridge(transport);
        // 不登记的键（扩展 MBean 不在 MBeanKey 里）不会凭空出现在计划中。
        assert!(bridge.plan_round(&[]).is_empty());
        let plan = bridge.plan_round(&[MBeanKey::Memory]);
        // 计划的生命周期不挂在 `&self` 上：桥的借用结束后计划仍可读——这正是
        // `PlannedRequest` 存自有名字而不是切片视图要买到的性质（借用检查就是断言）。
        drop(bridge);
        assert_eq!(plan.len(), 1, "Memory 一个对象一批");
        assert_eq!(plan[0].object_name, "java.lang:type=Memory");
        assert!(!plan[0].attributes.is_empty(), "空批次等于白跑一趟");
        let unique: std::collections::BTreeSet<&str> =
            plan[0].attributes.iter().map(String::as_str).collect();
        assert_eq!(
            unique.len(),
            plan[0].attributes.len(),
            "计划里不得有重复属性名"
        );
    }

    /// 帧身份为心跳时不得被当响应（`§15.6` 第 7 条的运行期噪声）。
    #[test]
    fn a_heartbeat_is_not_a_response() {
        let frame = Frame::Heartbeat(protocol::heartbeat(7, 1_000, None));
        let fault =
            JmxBridge::<fn(&BridgeRequest) -> Result<BridgeResponse, JpaError>>::gate_frame(frame)
                .expect_err("心跳不是响应");
        assert_eq!(
            fault,
            BridgeFault::Failed {
                code: "UNEXPECTED_HEARTBEAT".to_string(),
                message: "等待响应时收到心跳 seq=7".to_string(),
            }
        );
    }

    /// 桥反向发请求是契约外行为，必须点名而不是忽略。
    #[test]
    fn an_inbound_request_from_the_bridge_is_reported() {
        let frame = Frame::Request(protocol::request("b1", operation::PING, json!({})));
        let fault =
            JmxBridge::<fn(&BridgeRequest) -> Result<BridgeResponse, JpaError>>::gate_frame(frame)
                .expect_err("桥不该发请求");
        assert!(matches!(fault, BridgeFault::Failed { code, .. } if code == "UNEXPECTED_REQUEST"));
    }

    fn fresh_bridge<F>(transport: F) -> JmxBridge<F>
    where
        F: FnMut(&BridgeRequest) -> Result<BridgeResponse, JpaError>,
    {
        JmxBridge::new(
            transport,
            MetricCatalog::new(),
            Normalizer::new("jvm-handshake-test", None),
            MergePolicy::default(),
            Timeouts::default(),
            ReconnectPolicy::default(),
            Scheduler::default(),
        )
    }

    /// 配置校验要能挡住自相矛盾的超时（`read > operation` 会让一类失败消失）。
    #[test]
    fn the_bridge_validates_its_own_configuration() {
        let bridge = fresh_bridge(scripted(ok_with("x", json!({}))));
        bridge.validate().expect("默认配置自洽");
        let broken = JmxBridge::new(
            scripted(ok_with("x", json!({}))),
            MetricCatalog::new(),
            Normalizer::new("jvm-1", None),
            MergePolicy::default(),
            Timeouts {
                read: Duration::from_nanos(60_000_000_000),
                ..Timeouts::default()
            },
            ReconnectPolicy::default(),
            Scheduler::default(),
        );
        assert!(broken.validate().is_err(), "read 大于 operation 必须拒");
    }
    /// Rust 侧的操作名常量必须与 `JmxBridge.java` 的分派表**逐字一致**。
    ///
    /// 这不是形式主义：两侧各写一份字符串时，改一边忘一边产的是「桥收到未知操作、
    /// 回 `UNKNOWN_OPERATION` 且 `success=false`」——采集端把它读成一次普通的对象
    /// 级失败并继续，指标就这么静默少一族。用 `include_str!` 把 Java 源文本编进
    /// 用例，于是文件缺失/改名也编译不过（比运行时 `fs::read_to_string` 更硬）。
    #[test]
    fn operation_names_match_the_java_dispatch_table() {
        let java = include_str!("../java/com/jpa/bridge/JmxBridge.java");
        let rust = [
            operation::PING,
            operation::GET_INFO,
            operation::LIST_MBEANS,
            operation::READ_ATTRIBUTES,
            operation::READ_THREAD_INFO,
            operation::SHUTDOWN,
        ];
        // 1) Java 侧声明的 `OP_* = "..."` 字面量集合，必须与 Rust 侧的六个值相等。
        let declared: Vec<String> = java
            .lines()
            .filter(|line| line.contains("static final String OP_"))
            .filter_map(|line| line.split_once('='))
            .filter_map(|(_, rest)| rest.split_once(';'))
            .map(|(literal, _)| literal.trim().trim_matches('"').to_owned())
            .collect();
        let mut expected: Vec<String> = rust.iter().map(|name| (*name).to_owned()).collect();
        let mut actual = declared.clone();
        expected.sort();
        actual.sort();
        assert_eq!(
            expected, actual,
            "Java 的 OP_* 字面量与 Rust 的 operation 常量不再是同一份事实"
        );
        // 2) 光声明不算被支持：必须真的出现在分派条件里，否则请求会掉到
        //    「未知操作」分支——那是本用例要挡的第二种静默失败。
        for name in rust {
            let constant = format!("OP_{}", name.to_ascii_uppercase());
            let guard = format!("{constant}.equals(operation)");
            assert!(
                java.contains(&guard),
                "{name} 在 Java 侧声明了却没进分派表（缺 {guard}）"
            );
        }
        // 3) 协议版本与桥版本也必须是同一份事实，不能各自写死。
        assert!(
            java.contains(&format!(
                "static final String PROTOCOL_VERSION = \"{}\";",
                protocol::PROTOCOL_VERSION
            )),
            "Java 的 PROTOCOL_VERSION 与 collector-core::protocol 常量不符"
        );
        assert!(
            java.contains(&format!(
                "static final String BRIDGE_VERSION = \"{}\";",
                env!("CARGO_PKG_VERSION")
            )),
            "Java 的 BRIDGE_VERSION 与本 crate 版本不符（O1 冻结在 workspace 版本）"
        );
    }

    /// Java 侧的通配展开与 Rust 侧的 `decode_many` 是同一份线形的两端。
    ///
    /// 只改一边就会「Rust 等 `instances`、Java 发 `attributes`」，而两侧各自都合法：
    /// MemoryPool / GarbageCollector / BufferPool 三族会静默读不到（计划 §Stage 4
    /// 「九个标准 MBean 全在位」直接不成立）。故按字面锚点钉住，不做模糊匹配。
    #[test]
    fn the_java_side_expands_patterns_into_the_instances_key() {
        let java = include_str!("../java/com/jpa/bridge/JmxBridge.java");
        for anchor in [
            "isPattern()",
            "queryNames(",
            "\"instances\"",
            "\"matched\"",
            "\"truncated\"",
        ] {
            assert!(
                java.contains(anchor),
                "JmxBridge.java 缺少通配展开锚点 {anchor}：Rust 侧 decode_many 会读不到实例"
            );
        }
    }

    /// 通配展开的一个响应要落成**逐实例**快照，且请求清单也要按实例名归键。
    ///
    /// 这两件事必须同时成立：`absorb` 是按快照的 ObjectName 反查它被请求过哪些
    /// 属性的，清单若还挂在通配串上，`not_answered` 就永远查不到⇒「未应答」
    /// 台账静默断链（本轮真实踩过的缺陷）。
    #[test]
    fn a_pattern_response_lands_one_snapshot_per_instance() {
        let response = ok_with(
            "java.lang:type=GarbageCollector,name=*-1",
            json!({
                "object_name": "java.lang:type=GarbageCollector,name=*",
                "instances": [
                    {"object_name": "java.lang:type=GarbageCollector,name=G1 Young Generation",
                     "attributes": {"CollectionCount": {"state": "value", "value": 3}}},
                    {"object_name": "java.lang:type=GarbageCollector,name=G1 Old Gen",
                     "attributes": {"CollectionCount": {"state": "value", "value": 1}}}
                ],
                "matched": 2,
                "truncated": false
            }),
        );
        let mut bridge = fresh_bridge(scripted(response));
        bridge.state.go(ConnectionPhase::Connecting, at(0)).unwrap();
        bridge.state.go(ConnectionPhase::Connected, at(0)).unwrap();
        let round = bridge
            .read_round(&[MBeanKey::GarbageCollector], 1, at(1_000))
            .expect("一个响应带两份快照");
        assert_eq!(round.snapshots.len(), 2, "实例塔成一快照就丢了分代明细");
        assert!(round
            .snapshots
            .contains_key("java.lang:type=GarbageCollector,name=G1 Young Generation"));
        assert!(
            round.failures.is_empty(),
            "展开成功不该记失败：{:?}",
            round.failures
        );
        // 请求清单按**实例名**可查（不是通配串）。
        assert!(round
            .requested_of("java.lang:type=GarbageCollector,name=G1 Old Gen")
            .contains(&"CollectionCount"));
        assert!(
            round
                .requested_of("java.lang:type=GarbageCollector,name=*")
                .is_empty(),
            "通配串不再是快照的键，它也不该持有一份清单"
        );
    }

    /// 桥自报的 `partial` 必须**原样**进到本轮台账，不与属性缺席台账合并。
    #[test]
    fn the_bridge_self_reported_partial_reaches_the_round_verbatim() {
        let request = protocol::request(
            "java.lang:type=Memory-1",
            operation::READ_ATTRIBUTES,
            json!({}),
        );
        let mut response = protocol::ok_response(
            &request,
            json!({
                "object_name": "java.lang:type=Memory",
                "attributes": {"HeapMemoryUsage": {"state": "value", "value": 1}}
            }),
        );
        response.partial = Some(protocol::BridgePartial {
            collected: 2,
            missing: 1,
            reason: Some("NonHeapMemoryUsage 读失败".to_string()),
        });
        let mut bridge = fresh_bridge(scripted(response));
        bridge.state.go(ConnectionPhase::Connecting, at(0)).unwrap();
        bridge.state.go(ConnectionPhase::Connected, at(0)).unwrap();
        let round = bridge
            .read_round(&[MBeanKey::Memory], 1, at(1_000))
            .expect("部分成功不是失败");
        assert_eq!(round.partials.len(), 1);
        let note = &round.partials[0];
        assert_eq!(note.object_name, "java.lang:type=Memory");
        assert_eq!((note.collected, note.missing), (2, 1));
        assert_eq!(note.reason, "NonHeapMemoryUsage 读失败");
        // 快照照旧可用：不能因为桥自报 partial 就把它整块作废。
        assert_eq!(round.snapshots.len(), 1);
    }

    /// **通配名匹配零个实例要进失败台账**，而不是留一个空快照：
    /// 空快照会被归一器读成「没有缺口」，而那台 JVM 根本没这一族。
    #[test]
    fn a_pattern_matching_nothing_is_disclosed_not_stored_as_an_empty_snapshot() {
        let response = ok_with(
            "java.nio:type=BufferPool,name=*-1",
            json!({
                "object_name": "java.nio:type=BufferPool,name=*",
                "instances": [],
                "matched": 0,
                "truncated": false
            }),
        );
        let mut bridge = fresh_bridge(scripted(response));
        bridge.state.go(ConnectionPhase::Connecting, at(0)).unwrap();
        bridge.state.go(ConnectionPhase::Connected, at(0)).unwrap();
        let round = bridge
            .read_round(&[MBeanKey::BufferPool], 1, at(1_000))
            .expect("编排本身不失败");
        assert!(round.snapshots.is_empty(), "无实例不得伪装成一份空快照");
        assert_eq!(round.failures.len(), 1);
        assert!(
            round.failures[0].reason.contains("不是读取失败"),
            "原因串必须说清这是环境事实：{}",
            round.failures[0].reason
        );
    }

    /// 未握手就发线程详情 ⇒ 同样拒。它不走 `read_round`，因此必须单独钉一次：
    /// 一旦忘了这道门，一个 `Cancelled` 会话能在后台继续枚举目标线程。
    #[test]
    fn thread_detail_before_the_handshake_is_refused() {
        let response = ok_with("x", json!({"threads": []}));
        let mut bridge = fresh_bridge(move |_request| Ok(response.clone()));
        let err = bridge
            .thread_detail("td-1", 64, 0, false)
            .expect_err("DISCONNECTED 不接受线程详情");
        assert!(
            err.to_string().contains("DISCONNECTED"),
            "原因串要点名阶段：{err}"
        );
    }

    /// 线程详情发的是 `read_thread_info`，带 §3.7 的三个上限，且走整轮超时。
    ///
    /// 反证面：把操作名写错只会拿到 `UNKNOWN_OPERATION`（那在采集侧读成一个普通
    /// 对象失败），把 `max_threads` 漏了则在几千线程的目标上直接拿回全量。
    #[test]
    fn thread_detail_uses_the_method_only_the_bridge_can_call() {
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&asked);
        let transport = move |request: &BridgeRequest| -> Result<BridgeResponse, JpaError> {
            sink.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((
                    request.operation.clone(),
                    request.payload.clone(),
                    request.options.timeout_ms,
                ));
            Ok(ok_with(
                &request.request_id,
                json!({"object_name": "java.lang:type=Threading", "threads": []}),
            ))
        };
        let mut bridge = fresh_bridge(transport);
        bridge.state.go(ConnectionPhase::Connecting, at(0)).unwrap();
        bridge.state.go(ConnectionPhase::Connected, at(0)).unwrap();
        let raw = bridge
            .thread_detail("td-1", 32, 4, true)
            .expect("已连接可以详情");
        assert_eq!(
            raw.get("object_name")
                .and_then(jpa_collector_core::json::Value::as_str),
            Some("java.lang:type=Threading"),
            "必须交回桥自己读到的来源名，不是 Rust 侧的登记键"
        );
        let asked = asked
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (operation, payload, timeout) = &asked[0];
        assert_eq!(
            operation,
            operation::READ_THREAD_INFO,
            "方法调用不能走属性读"
        );
        assert_eq!(payload["max_threads"], json!(32));
        assert_eq!(payload["max_depth"], json!(4));
        assert_eq!(payload["thread_cpu_time"], json!(true));
        // 超时取 `operation` 而不是 `read`：桥侧是 `getThreadInfo` + 逐线程两次 invoke，
        // 拿单属性的 5 s 去卡它会产一个必然的 TIMEOUT。
        assert_eq!(
            *timeout,
            Some(Timeouts::default().operation.as_millis() as u64),
            "线程详情的超时必须来自整轮操作上限"
        );
        assert_eq!(
            asked.len(),
            1,
            "一轮详情只能发一条请求；多发就是绕过了 §8.2 的背压"
        );
    }

    /// `read_thread_info` 的响应过契约门：失败响应不能当成「零个线程」交回去。
    #[test]
    fn a_failed_thread_detail_response_is_not_read_as_an_empty_thread_set() {
        let transport = move |request: &BridgeRequest| -> Result<BridgeResponse, JpaError> {
            Ok(protocol::error_response(
                request,
                "ATTRIBUTE_UNAVAILABLE",
                "AllThreadIds 未返回 long[]：不猜线程集合",
            ))
        };
        let mut bridge = fresh_bridge(transport);
        bridge.state.go(ConnectionPhase::Connecting, at(0)).unwrap();
        bridge.state.go(ConnectionPhase::Connected, at(0)).unwrap();
        let err = bridge
            .thread_detail("td-1", 64, 0, false)
            .expect_err("success=false 必须报错");
        assert!(
            err.to_string().contains("AllThreadIds") || err.to_string().contains("long[]"),
            "桥的原始理由必须原样上抛：{err}"
        );
    }
}
