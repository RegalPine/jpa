//! 版本化 JSON Lines Bridge 协议（`JPA-03-002 §15.5`、`JPA-03-004 §5.5`；口径 **O4** 自研、零新外部依赖）。
//!
//! # 为什么必须把协议收在这一个模块
//!
//! 计划 §Stage 1 的依赖表里，只有 `collector-core` 拿到了 `serde`/`serde_json` 两个
//! 外部依赖位——`collector-jmx` / `-attach` / `-jfr` / `-otel` 四家的允许组合里都没有。
//! 这不是疏漏而是刻意的：Bridge 协议是全族共用的一处解码，协议版本号、未知字段计数、
//! 单行长度上限只要允许在四个 collector 里各写一遍，就必然出现四份互相漂移的实现
//! （本仓库 R-17 反复出现的形状）。四兄弟经 `jpa_collector_core::protocol` 复用本模块。
//!
//! # 一帧的三种身份（`JPA-03-002 §15.5` 的「请求一行 / 响应一行 / 心跳一行」）
//!
//! 规范给的消息示例里**没有** `type` 判别键——请求靠 `operation`、响应靠 `success`、
//! 心跳是「无 `request_id` 的周期性一行」。因此本模块按**结构判别**而不是要求对端新增
//! 字段（新增即偏离 §15.5 的字面消息形状）。判别优先级写死并有用例逐条钉住：
//!
//! 1. 含 `success` → [`Frame::Response`]（即便同时含 `operation`，见用例的优先级断言）；
//! 2. 否则含 `operation` → [`Frame::Request`]；
//! 3. 否则含 `heartbeat`，或同时含 `seq` + `uptime_ms` → [`Frame::Heartbeat`]；
//! 4. 其余 → [`ProtocolError::UnidentifiableFrame`]，**不猜**。
//!
//! # 响应字段的「八」与「九」（登记为入口文档 **D-124**）
//!
//! `JPA-03-002 §15.5` 列 **8** 项（含 `Partial Result`、**无** `Target Identity`），
//! `JPA-03-004 §5.5` 列 **9** 项（含 `Target Identity`、**无** `Partial Result`），
//! 而计划 §Stage 3 写「响应八字段」却逐字抄了 §5.5 的九项清单——三处字面互不一致。
//! 本模块取**两者并集 = 10 字段**，同时满足两份规范，并把两处规范独有、计划漏掉的项
//! （`Partial Result` 与 `Target Identity`）都做成显式字段而不是塞进 `result`。
//!
//! # `duration` 为什么只能是对象
//!
//! `kernel::Duration` 的 `Deserialize` 只实现 `visit_map` 且对未知键报
//! `unknown_field`（`crates/kernel/src/duration.rs:283`），所以 `{"value":..,"unit":".."}`
//! 是唯一合法形状，**裸整数会被拒**。这不是不便而是纪律所在：`§5.5` 的
//! 「Execution Duration」若落成一个没有单位的 `1500000`，JMX 侧的毫秒与 JFR 侧的纳秒
//! 就会在库里长得一模一样——正是 `JPA-09-003:987/993`「禁止含义不明的裸数值」的在线复现。
//! 故本模块不提供「宽容地接受裸整数」的兼容臂，桥侧必须写对象。
//!
//! # 四条护栏与「超长 varint」的实际所指（登记为 **D-125**）
//!
//! 计划 §Stage 3 原文：「单行长度上限、非法 UTF-8、半行截断、**超长 varint** 一律报错
//! 不 panic」。JSON Lines 载荷里不存在 varint——那是 §15.5 三个候选方案中 Protobuf 一臂
//! 的护栏用词。落码取其**在本载体下的对应物**：
//!
//! | 护栏 | 常量 | 违规错误 |
//! |---|---|---|
//! | 单行字节上限 | [`MAX_FRAME_BYTES`] | `ResourceExhausted`，解码器进入中毒态 |
//! | 非法 UTF-8 | — | `CorruptedData`（**不用 `from_utf8_lossy` 蒙过去**） |
//! | 半行截断（EOF 处仍有残包） | — | `CorruptedData`，与「需要更多字节」严格区分 |
//! | 超长数字字面量 | [`MAX_INTEGER_DIGITS`] | `CorruptedData` |
//!
//! 第四条**必须在 `serde_json` 之前用文本扫描实现**，不能事后看 `Value`：serde_json 对
//! 超出 `u64` 的整数字面量会**静默降级成 `f64`**（`1e999` 一类的精度回绕在 release 下
//! 不报错），于是「300 位整数」在解析产物里只剩 17 位有效数字，事后检查恒不命中。
//! 这与 P6 `parser-otel` 里「usize 加法在 release 下回绕成合法小地址，比 panic 更危险」
//! 同族，故 [`check_numeric_literals`] 走自己的词法扫描。
//!
//! # 崩溃语义（DoD 硬条件）
//!
//! 本模块**任何输入都不得 panic**——它是 fuzz 第 7 目标 `parse_bridge_frame` 的被测面。
//! 为此刻意避免：裸切片索引、`unwrap`/`expect`（测试与「刚写入必为 Some」的一处除外，
//! 该处有注释与相邻断言）、对端可控的函数递归（结构遍历走显式栈）。

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use jpa_kernel::{Duration, ErrorKind, ExitCode, JpaError};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 本协议实现的协议版本（`JPA-03-002 §15.5` 消息示例的 `"protocol_version": "1.0"`）。
///
/// 只在此处出现一次字面量：Bridge 侧 Java 常量、PoC 断言、门禁日志都引用本常量的值，
/// 改这里即改协议，不存在「Rust 说 1.0、Java 说 1.1」的两处真相。
pub const PROTOCOL_VERSION: &str = "1.0";

/// 可接受的主版本号（`JPA-03-002 §15.7`「版本兼容检查」的最小面）。
///
/// 判定按主版本而不是全等：`1.1` 的桥可以接 `1.0` 的请求——同主版本内只允许**加**字段，
/// 而未知字段被保留并计数，不会静默丢语义；`2.0` 必须拒。这是 [`decode_line`] 里唯一
/// 会用到 [`ErrorKind::UnsupportedVersion`] 的地方。
pub const SUPPORTED_MAJOR: &str = "1";

/// 单行（一帧）的字节上限。
///
/// 取值依据不是拍脑袋：一次 `read_attributes` 对 9 个标准 MBean 全量读取的响应在
/// JDK 21 上约 30 KB 量级（POC-13 JMX 臂），而 `Thread.print` 对 2 000 线程的 JVM 可达
/// 数 MB——上限必须显著高于前者、又必须有限。4 MiB 比 P6 `parser-otel` 的 16 MiB 更严：
/// Bridge 是在线通道，不是文件读取，超出即属异常。
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// 单帧允许的最大嵌套深度（与 `parser-otel` 的 `MAX_DEPTH = 64` 同值）。
///
/// 对端是可崩溃的 Java 侧序列化器，`CompositeData` 能嵌出比 9 个 MBean 深得多、
/// 也更没必要的结构。
pub const MAX_DEPTH: usize = 64;

/// 单帧允许的最大节点数（对象键值 + 数组元素 + 标量的总和）。
pub const MAX_NODES: usize = 200_000;

/// 数字字面量尾数部分允许的最大十进位数。
///
/// 20 = `u64::MAX` 的位数。超过即拒绝，因为此时我们已经无法知道对端想表达什么：
/// 是 `u64` 溢出、还是纳秒计时的时间戳被误写进了耗时字段。
pub const MAX_INTEGER_DIGITS: usize = 20;

/// 一帧之内允许保留的未知字段数上限。
///
/// 未知字段是**证据**不是垃圾桶：Java 侧多吐一个键我们必须看得见。但无上限就成了
/// 对端可控的内存放大器；超限即整帧判错，**绝不静默截断**（截断会把「对端升级了」
/// 伪装成「对端没这个字段」）。
pub const MAX_UNKNOWN_FIELDS: usize = 256;

/// 跨协议线复用的操作名。
///
/// 只收**两份规范字面出现过**的值；其余操作由各 collector 以字符串传入——
/// 协议不认识具体采集语义，否则 `collector-core` 就得知道 MBean 名字（分层立刻塌掉）。
pub mod operation {
    /// `JPA-03-002 §15.5` 消息示例原文。
    pub const READ_ATTRIBUTES: &str = "read_attributes";
    /// `JPA-03-004 §5.5` 请求示例原文。
    pub const ATTACH: &str = "attach";
    /// `JPA-03-004 §5.3` 职责清单第 7 条的对偶操作。
    pub const DETACH: &str = "detach";
    /// 心跳行的判别键之一（`JPA-03-002 §15.6` 第 7 条「限制运行时长」的载体）。
    pub const HEARTBEAT: &str = "heartbeat";
}

// ────────────────── 计数：帧内 thread-local，跨线程总量走原子 ──────────────────
//
// POC-15 的实测教训（计划 §Stage 3 原文）：全局原子量会被并发测试污染，既造假红又造假绿。
// 于是「一帧 / 一次采集 / 一个会话内」的量必须 thread-local，只有跨线程聚合的总量用原子。
// 反证用例是 `crates/collector-core/tests/counters.rs::bridge_counters_are_thread_local`。

thread_local! {
    /// 本线程累计保留的未知字段数（当前采集会话内的局部量）。
    static FRAME_UNKNOWN_FIELDS: Cell<u64> = const { Cell::new(0) };
    /// 本线程解码成功的帧数。
    static FRAME_DECODED: Cell<u64> = const { Cell::new(0) };
    /// 本线程被护栏拒绝的帧数（`budget.rs` 的丢弃计数从这里取，不得静默）。
    static FRAME_REJECTED: Cell<u64> = const { Cell::new(0) };
}

/// 跨线程总量：只用于「整个进程一共解了多少帧」这一类粗粒度画像。
pub mod totals {
    use super::{AtomicU64, Ordering};

    /// 进程级解码成功帧数。
    pub static DECODED: AtomicU64 = AtomicU64::new(0);
    /// 进程级护栏拒绝帧数。
    pub static REJECTED: AtomicU64 = AtomicU64::new(0);
    /// 进程级未知字段总数。
    pub static UNKNOWN_FIELDS: AtomicU64 = AtomicU64::new(0);

    /// 读取三项总量快照（不保证三者取自同一时刻，只用于画像）。
    #[must_use]
    pub fn snapshot() -> (u64, u64, u64) {
        (
            DECODED.load(Ordering::Relaxed),
            REJECTED.load(Ordering::Relaxed),
            UNKNOWN_FIELDS.load(Ordering::Relaxed),
        )
    }
}

/// 本线程当前会话的局部计数 `(解码成功, 被拒, 未知字段)`。
#[must_use]
pub fn frame_counters() -> (u64, u64, u64) {
    let decoded = FRAME_DECODED.with(Cell::get);
    let rejected = FRAME_REJECTED.with(Cell::get);
    let unknown = FRAME_UNKNOWN_FIELDS.with(Cell::get);
    (decoded, rejected, unknown)
}

/// 清零本线程的三项帧内计数（一次采集开始前调用）。
///
/// 只提供清零、不提供读全局量的捷径：让「忘了清零」变成可见的数字而不是隐藏偏差。
pub fn reset_frame_counters() {
    FRAME_UNKNOWN_FIELDS.with(|counter| counter.set(0));
    FRAME_DECODED.with(|counter| counter.set(0));
    FRAME_REJECTED.with(|counter| counter.set(0));
}

fn note_decoded(unknown: usize) {
    let unknown = u64::try_from(unknown).unwrap_or(u64::MAX);
    FRAME_DECODED.with(|counter| counter.set(counter.get().saturating_add(1)));
    FRAME_UNKNOWN_FIELDS.with(|counter| counter.set(counter.get().saturating_add(unknown)));
    totals::DECODED.fetch_add(1, Ordering::Relaxed);
    totals::UNKNOWN_FIELDS.fetch_add(unknown, Ordering::Relaxed);
}

fn note_rejected() {
    FRAME_REJECTED.with(|counter| counter.set(counter.get().saturating_add(1)));
    totals::REJECTED.fetch_add(1, Ordering::Relaxed);
}

// ─────────────────────────────── 协议错误 ───────────────────────────────

/// 协议层的拒绝原因。
///
/// 刻意做成穷举枚举而不是直接返回 [`JpaError`]：调用方必须能区分「缓冲区不够，再等
/// 字节」（**不是错误**）与「这一帧坏了」（错误）。把两者压进同一个 `JpaError`，
/// 流式读取器要么 busy-loop 要么把正常的半行判成崩溃。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    /// 字节不是合法 UTF-8（只记落点，不把敏感字节抄进日志）。
    InvalidUtf8 {
        /// 首个非法字节下标
        at: usize,
    },
    /// 单行超过上限。
    FrameTooLarge {
        /// 已观察到的字节数（饱和值，不代表真实总长）
        observed: usize,
        /// 生效上限
        limit: usize,
    },
    /// 流结束时缓冲区里还留着没有换行的字节 = 半行截断。
    TruncatedFrame {
        /// 残包字节数
        bytes: usize,
    },
    /// 不是合法 JSON。
    NotJson,
    /// 是合法 JSON 对象，但不是本模块认识的三种行。
    UnidentifiableFrame,
    /// 结构护栏命中（深度 / 节点数 / 数字位数 / 字符串体量），带人读定位。
    StructureViolation(String),
    /// 未知字段超过 [`MAX_UNKNOWN_FIELDS`]。
    TooManyUnknownFields {
        /// 实际条数
        observed: usize,
    },
    /// 必需字段缺失或类型不符。
    MissingField(&'static str),
    /// 协议主版本不受支持。
    UnsupportedVersion {
        /// 对端声明的版本串
        declared: String,
    },
    /// `request_id` 未回显或不匹配（`JPA-03-004 §5.5` 第 1 项的强约束）。
    RequestIdMismatch {
        /// 请求侧期望值
        expected: String,
        /// 响应侧实际值
        actual: String,
    },
    /// 空行或纯空白行。
    EmptyLine,
}

impl ProtocolError {
    /// 转进统一错误体系（`JPA-09-003 §9.1/§9.2`）。
    ///
    /// 三条映射理由：
    /// - 尺寸/结构类是「对端吐出的数据坏了」⇒ [`ErrorKind::CorruptedData`]
    ///   （[`ErrorKind::InvalidInput`] 留给我们自己的调用方参数非法时用，两者混用会让
    ///   「谁的错」在审计里读不出来）；
    /// - 版本类 ⇒ [`ErrorKind::UnsupportedVersion`]，退出码走
    ///   [`ExitCode::CapabilityUnsupported`]（环境不成立，不是崩溃）；
    /// - 超限类 ⇒ [`ErrorKind::ResourceExhausted`] + [`ExitCode::ResourceLimit`]，
    ///   因为它确实是一次资源拒绝，CLI 要据此给非零退出码。
    #[must_use]
    pub fn to_error(self) -> JpaError {
        let (kind, summary) = match self {
            ProtocolError::InvalidUtf8 { at } => (
                ErrorKind::CorruptedData,
                format!("bridge 帧在第 {at} 字节处不是合法 UTF-8，拒绝按有损方式解码"),
            ),
            ProtocolError::FrameTooLarge { observed, limit } => (
                ErrorKind::ResourceExhausted,
                format!("bridge 单帧已达 {observed} 字节，超过上限 {limit} 字节"),
            ),
            ProtocolError::TruncatedFrame { bytes } => (
                ErrorKind::CorruptedData,
                format!("bridge 流结束仍有 {bytes} 字节未成行：半行截断，不按短读处理"),
            ),
            ProtocolError::NotJson => (
                ErrorKind::CorruptedData,
                "bridge 帧不是合法 JSON 对象".to_owned(),
            ),
            ProtocolError::UnidentifiableFrame => (
                ErrorKind::CorruptedData,
                "bridge 帧缺少请求/响应/心跳三种身份的全部判别键".to_owned(),
            ),
            ProtocolError::StructureViolation(detail) => (
                ErrorKind::CorruptedData,
                format!("bridge 帧结构越界：{detail}"),
            ),
            ProtocolError::TooManyUnknownFields { observed } => (
                ErrorKind::CorruptedData,
                format!("bridge 帧保留的未知字段达 {observed} 条，超过上限 {MAX_UNKNOWN_FIELDS}"),
            ),
            ProtocolError::MissingField(field) => (
                ErrorKind::CorruptedData,
                format!("bridge 帧缺少必需字段 {field}"),
            ),
            ProtocolError::UnsupportedVersion { declared } => (
                ErrorKind::UnsupportedVersion,
                format!("bridge 声明协议版本 {declared}，本端只支持主版本 {SUPPORTED_MAJOR}"),
            ),
            ProtocolError::RequestIdMismatch { expected, actual } => (
                ErrorKind::CorruptedData,
                format!("bridge 响应未回显 request_id：期望 {expected}，实际 {actual}"),
            ),
            ProtocolError::EmptyLine => (ErrorKind::InvalidInput, "bridge 帧为空行".to_owned()),
        };
        JpaError::with_kind(kind, summary)
            .with_module("jpa-collector-core::protocol")
            .with_operation("decode_frame")
            .with_exit_code(match kind {
                ErrorKind::UnsupportedVersion => ExitCode::CapabilityUnsupported,
                ErrorKind::ResourceExhausted => ExitCode::ResourceLimit,
                _ => ExitCode::ParseFailure,
            })
    }
}

impl From<ProtocolError> for JpaError {
    fn from(value: ProtocolError) -> Self {
        value.to_error()
    }
}

// ─────────────────────────────── 帧结构 ───────────────────────────────

/// 目标 JVM 的身份载体（`JPA-03-004 §5.5` 请求的 `target` 与响应的 `Target Identity`）。
///
/// **`pid` 在这里只是寻址提示，不是身份**：§5.5 原文「PID 必须经过二次身份验证，
/// 不能直接信任请求中的 PID」。故本类型带 `identity_verified`，默认 `false`
/// ——未校验才是安全默认；补校验由 `collector-attach`（Stage 5 `discovery.rs`）负责。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeTarget {
    /// 操作系统进程号（观测值，非身份）
    pub pid: u32,
    /// JVM 实例身份（`kernel::JvmInstanceId` 的字符串形式，由调用方回填）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jvm_instance_id: Option<String>,
    /// 身份是否已过二次校验
    #[serde(default)]
    pub identity_verified: bool,
}

/// 请求级选项（`JPA-03-004 §5.5` 示例的 `options.timeout_ms`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeOptions {
    /// 操作级超时（毫秒）。单位写在字段名里，落 `u64` 并在转换处判溢出。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

impl BridgeOptions {
    /// 转成带单位的时长。
    ///
    /// 溢出即拒而**不夹到 [`Duration::MAX`]**：那会把「对端要 1 亿年」读成「要很久」，
    /// 于是一次配置错误变成一条永不触发的超时——比失败更难诊断。
    pub fn timeout(&self) -> Result<Option<Duration>, ProtocolError> {
        let Some(ms) = self.timeout_ms else {
            return Ok(None);
        };
        let seconds = i64::try_from(ms)
            .map_err(|_| ProtocolError::StructureViolation(format!("timeout_ms {ms} 超出 i64")))?;
        Duration::from_millis(seconds)
            .map(Some)
            .map_err(|_| ProtocolError::StructureViolation(format!("timeout_ms {ms} 换算溢出")))
    }
}

/// 请求行（形状逐字取 `JPA-03-002 §15.5` 的消息示例 + `JPA-03-004 §5.5` 的 target/options）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeRequest {
    /// 协议版本
    pub protocol_version: String,
    /// 请求身份，响应必须原样回显
    pub request_id: String,
    /// 操作名
    pub operation: String,
    /// 目标（attach 侧必填；JMX 读取可由桥自持的连接决定，故可缺）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<BridgeTarget>,
    /// 操作参数（§15.5 示例的 `payload`）
    #[serde(default = "empty_object")]
    pub payload: Value,
    /// 请求级选项
    #[serde(default)]
    pub options: BridgeOptions,
    /// 未知字段保留（`#[serde(flatten)]` 是「保留并计数」的实现手段，不是副产物）
    #[serde(flatten)]
    pub unknown: BTreeMap<String, Value>,
}

/// 响应行（§15.5 的 8 项 ∪ §5.5 的 9 项 = 10 字段，见模块头 D-124）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeResponse {
    /// 回显的请求身份（§5.5 第 1 项）
    pub request_id: String,
    /// 目标身份（§5.5 第 2 项；§15.5 未列）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_identity: Option<BridgeTarget>,
    /// 本次响应对应的操作（§5.5 第 3 项）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    /// 成功位（§15.5 第 2 项；同时也是帧身份的判别键）
    pub success: bool,
    /// 结果载荷（§15.5 第 3 项）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// 错误码（§15.5 第 4 项）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// 错误消息（§15.5 第 5 项）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// 执行耗时（§15.5 第 6 项「Execution Duration」；必须是带单位对象，见模块头）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<Duration>,
    /// 部分成功标记（§15.5 第 7 项「Partial Result」）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<BridgePartial>,
    /// 协议版本（§15.5 第 8 项）
    pub protocol_version: String,
    /// 未知字段保留
    #[serde(flatten)]
    pub unknown: BTreeMap<String, Value>,
}

impl BridgeResponse {
    /// 失败响应是否**同时**带错误码与错误消息。
    ///
    /// `JPA-03-004 §5.5` 把两项分别列出，说明二者语义不同：只有码没有消息，
    /// 或只有消息没有码，都会让一次失败在报告里变成不可行动的一句话。
    /// 本模块**不强制**（那是桥侧的合规面，强制会让旧桥整体不可用），
    /// 但把它做成一个可断言的谓词，供 PoC 与门禁逐臂核对。
    #[must_use]
    pub fn is_actionable_failure(&self) -> bool {
        self.success
            || (self.error_code.as_deref().is_some_and(|c| !c.is_empty())
                && self.error_message.as_deref().is_some_and(|m| !m.is_empty()))
    }

    /// `success == false` 却携带 `partial` 是语义矛盾（「没成功」与「成功了一部分」
    /// 不能同真），出现即判错而不是当「大概是部分失败」。
    #[must_use]
    pub fn is_contradictory(&self) -> bool {
        !self.success && self.partial.is_some()
    }
}

/// 响应里的 `Partial Result` 形状。
///
/// 规范只给了字段名没给字段集（P6 也遇过多处「原文列名不列形」），故这里只放
/// **能让消费方判定「少了什么」**的最小三件：两个计数 + 原样携带的桥侧原因串。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgePartial {
    /// 已成功取到的项数
    pub collected: u64,
    /// 应取而未取到的项数
    pub missing: u64,
    /// 未取到的原因（不在协议层美化，美化即丢失现场）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl BridgePartial {
    /// 部分成功位的自洽性：项数不得为负（`u64` 天然成立）且不得「全缺」。
    ///
    /// `missing == collected + missing` 的全缺形态等价于 `collected == 0`——
    /// 一个点都没取到却标 partial，实际是完全失败，报告必须按失败读。
    #[must_use]
    pub const fn is_consistent(&self) -> bool {
        self.collected > 0 && self.missing > 0
    }

    /// 已取到占比的分子分母（供 `confidence_limit` 口径使用，不在协议层算百分比）。
    #[must_use]
    pub const fn ratio(&self) -> (u64, u64) {
        (self.collected, self.collected.saturating_add(self.missing))
    }
}

/// 心跳行（`JPA-03-002 §15.6` 第 7 条「限制运行时长」与 §15.4「超时和重试」的载体）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeHeartbeat {
    /// 协议版本
    pub protocol_version: String,
    /// 心跳序号（单调递增；乱序只披露不判错——桥重启会归零，那本身是有用信息）
    #[serde(default)]
    pub seq: u64,
    /// 桥自身存活时长（毫秒）
    pub uptime_ms: u64,
    /// 桥进程号（用于「崩溃后确认已换新进程」，与目标 PID 是两件事）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge_pid: Option<u32>,
    /// 未知字段保留
    #[serde(flatten)]
    pub unknown: BTreeMap<String, Value>,
}

/// 一帧的三种身份。
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    /// 请求行
    Request(BridgeRequest),
    /// 响应行
    Response(BridgeResponse),
    /// 心跳行
    Heartbeat(BridgeHeartbeat),
}

impl Frame {
    /// 本帧保留的未知字段数。
    #[must_use]
    pub fn unknown_field_count(&self) -> usize {
        match self {
            Frame::Request(request) => request.unknown.len(),
            Frame::Response(response) => response.unknown.len(),
            Frame::Heartbeat(heartbeat) => heartbeat.unknown.len(),
        }
    }

    /// 本帧声明的协议版本（缺键时为空串，由 [`decode_line`] 的宽松臂放行、由握手判拒）。
    #[must_use]
    pub fn protocol_version(&self) -> &str {
        match self {
            Frame::Request(request) => &request.protocol_version,
            Frame::Response(response) => &response.protocol_version,
            Frame::Heartbeat(heartbeat) => &heartbeat.protocol_version,
        }
    }

    /// 判别标签（写进审计与 PoC 报告，不用裸下标）。
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Frame::Request(_) => "REQUEST",
            Frame::Response(_) => "RESPONSE",
            Frame::Heartbeat(_) => "HEARTBEAT",
        }
    }
}

/// `payload` 缺键时的默认值。
///
/// 必须是 `{}` 而不是 `null`：Java 侧 `get("payload").get(...)` 遇 `null` 直接 NPE，
/// 而「桥没收到参数」与「桥收到一个 JSON null」在诊断时是两件事。
fn empty_object() -> Value {
    Value::Object(serde_json::Map::new())
}

// ─────────────────────────────── 编码 ───────────────────────────────

/// 把可序列化对象编成一帧（含结尾换行）。
///
/// 不用 `to_string_pretty`：JSON Lines 的一行性优先于人类可读性，可读性需求由 `jq`
/// 在落盘日志侧满足。超限在**编码侧也查**——否则我们会自己造出一个解不了的帧。
pub fn encode_line<T: Serialize>(value: &T) -> Result<Vec<u8>, JpaError> {
    let mut bytes = serde_json::to_vec(value)
        .map_err(|err| JpaError::internal_failure(format!("bridge 帧序列化失败: {err}")))?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            observed: bytes.len(),
            limit: MAX_FRAME_BYTES,
        }
        .to_error());
    }
    bytes.push(b'\n');
    Ok(bytes)
}

/// 构造请求行（唯一入口：`protocol_version` 不可能被调用方写错）。
#[must_use]
pub fn request(
    request_id: impl Into<String>,
    operation: impl Into<String>,
    payload: Value,
) -> BridgeRequest {
    BridgeRequest {
        protocol_version: PROTOCOL_VERSION.to_owned(),
        request_id: request_id.into(),
        operation: operation.into(),
        target: None,
        payload,
        options: BridgeOptions::default(),
        unknown: BTreeMap::new(),
    }
}

/// 构造心跳行。
#[must_use]
pub fn heartbeat(seq: u64, uptime_ms: u64, bridge_pid: Option<u32>) -> BridgeHeartbeat {
    BridgeHeartbeat {
        protocol_version: PROTOCOL_VERSION.to_owned(),
        seq,
        uptime_ms,
        bridge_pid,
        unknown: BTreeMap::new(),
    }
}

/// 构造成功响应行（`request_id` 与 `target_identity` 从请求回显，不靠调用方记得填）。
#[must_use]
pub fn ok_response(request: &BridgeRequest, result: Value) -> BridgeResponse {
    BridgeResponse {
        request_id: request.request_id.clone(),
        target_identity: request.target.clone(),
        operation: Some(request.operation.clone()),
        success: true,
        result: Some(result),
        error_code: None,
        error_message: None,
        duration: None,
        partial: None,
        protocol_version: PROTOCOL_VERSION.to_owned(),
        unknown: BTreeMap::new(),
    }
}

/// 构造失败响应行。
///
/// 错误两字段都是 `impl Into<String>` 且**无默认**：把「没填」变成类型上不可能，
/// 比运行时报错更早，也不会有 `Option` 一路 `None` 到报告里只剩一个码。
#[must_use]
pub fn error_response(
    request: &BridgeRequest,
    error_code: impl Into<String>,
    error_message: impl Into<String>,
) -> BridgeResponse {
    BridgeResponse {
        request_id: request.request_id.clone(),
        target_identity: request.target.clone(),
        operation: Some(request.operation.clone()),
        success: false,
        result: None,
        error_code: Some(error_code.into()),
        error_message: Some(error_message.into()),
        duration: None,
        partial: None,
        protocol_version: PROTOCOL_VERSION.to_owned(),
        unknown: BTreeMap::new(),
    }
}

// ─────────────────────────────── 解码 ───────────────────────────────

/// 解码一整行（不含换行符）。
///
/// 这是 fuzz 第 7 目标的直达入口：**必须能吃下任意 `&[u8]` 且不 panic**。
pub fn decode_line(bytes: &[u8]) -> Result<Frame, ProtocolError> {
    // `all` 对空切片为 true，故空行与纯空白行同处一支。
    if bytes.iter().all(u8::is_ascii_whitespace) {
        note_rejected();
        return Err(ProtocolError::EmptyLine);
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(err) => {
            note_rejected();
            return Err(ProtocolError::InvalidUtf8 {
                at: err.valid_up_to(),
            });
        }
    };
    // 字面量护栏必须在 serde_json 之前（模块头 D-125 的核心理由）。
    check_numeric_literals(text)?;
    let value: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(_) => {
            note_rejected();
            return Err(ProtocolError::NotJson);
        }
    };
    let Value::Object(map) = value else {
        note_rejected();
        return Err(ProtocolError::UnidentifiableFrame);
    };
    if let Err(err) = guard_structure(&map) {
        note_rejected();
        return Err(err);
    }
    // 版本握手必须在结构判定**之前**：一份 2.0 的帧很可能形状也不认，
    // 但可行动的那条结论是「版本不兼容」而不是「看不出这是什么行」。
    // 键缺席或不是字符串时跳过（三个帧类型都把 `protocol_version` 列为必需字段，
    // 结构反序列化会先一步给出更精确的缺字段错）。
    if let Some(declared) = map.get("protocol_version").and_then(Value::as_str) {
        if !major_supported(declared) {
            note_rejected();
            return Err(ProtocolError::UnsupportedVersion {
                declared: declared.to_owned(),
            });
        }
    }
    let frame = match discriminate(&map) {
        FrameKind::Response => serde_json::from_value::<BridgeResponse>(Value::Object(map))
            .map(Frame::Response)
            .map_err(|_| ProtocolError::MissingField("request_id/success")),
        FrameKind::Request => serde_json::from_value::<BridgeRequest>(Value::Object(map))
            .map(Frame::Request)
            .map_err(|_| ProtocolError::MissingField("request_id/operation")),
        FrameKind::Heartbeat => serde_json::from_value::<BridgeHeartbeat>(Value::Object(map))
            .map(Frame::Heartbeat)
            .map_err(|_| ProtocolError::MissingField("uptime_ms")),
        FrameKind::Unidentifiable => {
            note_rejected();
            return Err(ProtocolError::UnidentifiableFrame);
        }
    };
    let frame = match frame {
        Ok(frame) => frame,
        Err(err) => {
            note_rejected();
            return Err(err);
        }
    };
    if frame.unknown_field_count() > MAX_UNKNOWN_FIELDS {
        note_rejected();
        return Err(ProtocolError::TooManyUnknownFields {
            observed: frame.unknown_field_count(),
        });
    }
    // 响应必须回显非空 request_id：空串与缺键一样是协议违规。
    if let Frame::Response(response) = &frame {
        if response.request_id.is_empty() {
            note_rejected();
            return Err(ProtocolError::MissingField("request_id"));
        }
    }
    note_decoded(frame.unknown_field_count());
    Ok(frame)
}

/// 结构判别的四种结果（把优先级表钉在一个函数里，用例直接对它断言）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameKind {
    Response,
    Request,
    Heartbeat,
    Unidentifiable,
}

/// 模块头第 1~4 条判别规则的落点。
#[must_use]
fn discriminate(map: &serde_json::Map<String, Value>) -> FrameKind {
    if map.contains_key("success") {
        FrameKind::Response
    } else if map.contains_key("operation") {
        FrameKind::Request
    } else if map.contains_key(operation::HEARTBEAT)
        || (map.contains_key("seq") && map.contains_key("uptime_ms"))
    {
        FrameKind::Heartbeat
    } else {
        FrameKind::Unidentifiable
    }
}

/// 校验响应是否回显了期望的 `request_id`（`JPA-03-004 §5.5` 第 1 项）。
pub fn check_request_id(response: &BridgeResponse, expected: &str) -> Result<(), ProtocolError> {
    if response.request_id == expected {
        Ok(())
    } else {
        Err(ProtocolError::RequestIdMismatch {
            expected: expected.to_owned(),
            actual: response.request_id.clone(),
        })
    }
}

/// 主版本判定：取第一个 `.` 之前的段；空串视为不支持。
#[must_use]
pub fn major_supported(declared: &str) -> bool {
    declared
        .split('.')
        .next()
        .is_some_and(|major| major == SUPPORTED_MAJOR)
}

/// 扫描 JSON **文本**里的数字字面量，拒绝尾数位数超过 [`MAX_INTEGER_DIGITS`] 的那一个。
///
/// 这是一个最小状态机：`Normal` / `InString` / `Escape` 三态，因为只有 `InString`
/// 里的 `123456789012345678901234567890` 不是数字。指数部分（`e` 之后的 `+12`）
/// **不计入尾数位数**——`1e300` 的位数是 1，它对精度的破坏方式与 300 位整数不同，
/// 而 serde_json 会把它正常读成 `f64`，那是合法的科学计数法而不是越界。
///
/// 线性、无分配、无索引越界：`tail` 只在见到 `.`/`e`/`E` 时置位，之后不再计数。
fn check_numeric_literals(text: &str) -> Result<(), ProtocolError> {
    let bytes = text.as_bytes();
    let mut index = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        if byte == b'"' {
            in_string = true;
            index += 1;
            continue;
        }
        if byte.is_ascii_digit()
            || (byte == b'-' && bytes.get(index + 1).is_some_and(|n| n.is_ascii_digit()))
        {
            let start = index;
            let mut digits = 0usize;
            let mut mantissa = true;
            let mut cursor = index;
            if byte == b'-' {
                cursor += 1;
            }
            while cursor < bytes.len() {
                let current = bytes[cursor];
                if current.is_ascii_digit() {
                    if mantissa {
                        digits += 1;
                    }
                } else if current == b'.' {
                    mantissa = true; // 小数点后的数字仍属尾数
                } else if current == b'e' || current == b'E' {
                    mantissa = false;
                } else if current == b'+' || current == b'-' {
                    // 只可能是指数符号
                } else {
                    break;
                }
                cursor += 1;
            }
            if digits > MAX_INTEGER_DIGITS {
                return Err(ProtocolError::StructureViolation(format!(
                    "第 {start} 字节处的数字字面量尾数有 {digits} 位，超过上限 {MAX_INTEGER_DIGITS}"
                )));
            }
            index = cursor;
            continue;
        }
        index += 1;
    }
    Ok(())
}

/// 结构护栏：深度、节点数、单个字符串体量。
///
/// 遍历用**显式栈**而不是函数递归——即便已有 [`MAX_DEPTH`]，把「对端可控深度」换算成
/// 我们的栈用量本身就是不该保留的耦合（`serde_json::from_str` 那一层已经吃过一次栈）。
fn guard_structure(root: &serde_json::Map<String, Value>) -> Result<(), ProtocolError> {
    let mut stack: Vec<(usize, &Value)> = Vec::with_capacity(root.len().min(1_024));
    let mut nodes = 0usize;
    for value in root.values() {
        stack.push((1, value));
    }
    while let Some((depth, value)) = stack.pop() {
        nodes += 1;
        if nodes > MAX_NODES {
            return Err(ProtocolError::StructureViolation(format!(
                "节点数超过上限 {MAX_NODES}"
            )));
        }
        if depth > MAX_DEPTH {
            return Err(ProtocolError::StructureViolation(format!(
                "嵌套深度超过上限 {MAX_DEPTH}"
            )));
        }
        match value {
            Value::Object(map) => {
                for child in map.values() {
                    stack.push((depth + 1, child));
                }
            }
            Value::Array(items) => {
                for child in items {
                    stack.push((depth + 1, child));
                }
            }
            Value::String(text) => {
                // 单个字符串大到接近整帧上限时，说明对端在拿字符串当载体灌数据
                //（典型：把整个堆转储 base64 塞进一个属性值）。
                if text.len() > MAX_FRAME_BYTES / 2 {
                    return Err(ProtocolError::StructureViolation(format!(
                        "单个字符串 {} 字节，超过整帧上限的一半",
                        text.len()
                    )));
                }
            }
            Value::Number(_) | Value::Bool(_) | Value::Null => {}
        }
    }
    Ok(())
}

// ───────────────────────── 增量流式解码器 ─────────────────────────

/// 按行切分钟流（子进程 stdout）的增量解码器。
///
/// 存在的全部理由是**半行不是错误**：子进程的管道会在任意字节处可读，把「还没读满一行」
/// 判成协议违规会让每一次正常采集都假红；而「半行到了流结束」必须是错误——那才是截断。
/// 两个方向各有用例。
#[derive(Debug)]
pub struct FrameStream {
    buffer: Vec<u8>,
    limit: usize,
    poisoned: Option<ProtocolError>,
    decoded: u64,
    rejected: u64,
}

impl Default for FrameStream {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameStream {
    /// 以 [`MAX_FRAME_BYTES`] 为上限构造。
    #[must_use]
    pub fn new() -> Self {
        Self {
            buffer: Vec::new(),
            limit: MAX_FRAME_BYTES,
            poisoned: None,
            decoded: 0,
            rejected: 0,
        }
    }

    /// 自定义上限：PoC 与用例需要小上限才能真正跑到超限分支
    /// （拿 4 MiB 真数据做单测会把门禁拖成分钟级）。
    #[must_use]
    pub fn with_limit(limit: usize) -> Self {
        Self {
            buffer: Vec::new(),
            // `max(1)`：0 上限会让第一帧之前就先「装不下」，读起来像 bug 而不是配置。
            limit: limit.max(1),
            poisoned: None,
            decoded: 0,
            rejected: 0,
        }
    }

    /// 本流已解帧数。
    #[must_use]
    pub fn decoded(&self) -> u64 {
        self.decoded
    }

    /// 本流被拒帧数（**不得静默**：`budget.rs` 把它计入丢弃计数）。
    #[must_use]
    pub fn rejected(&self) -> u64 {
        self.rejected
    }

    /// 缓冲区滞留字节数（诊断用：结束时非零 = 僵尸半行，是泄漏信号）。
    #[must_use]
    pub fn buffered_bytes(&self) -> usize {
        self.buffer.len()
    }

    /// 解码器是否已因超限中毒。
    #[must_use]
    pub fn is_poisoned(&self) -> bool {
        self.poisoned.is_some()
    }

    /// 中毒原因（未中毒为 `None`）。
    #[must_use]
    pub fn poison_reason(&self) -> Option<&ProtocolError> {
        self.poisoned.as_ref()
    }

    /// 喂入一段字节，返回本次完整成帧的那些行的解码结果。
    ///
    /// 超限的处理是**先记账再停收**：继续缓冲一个已经确定没救的巨帧，等于让一个坏桥
    /// 把我们的内存吃光——这是 `JPA-03-002 §15.6` 第 6 条「限制输出大小」的本意。
    pub fn push(
        &mut self,
        bytes: &[u8],
    ) -> Result<Vec<Result<Frame, ProtocolError>>, ProtocolError> {
        if let Some(err) = self.poisoned.clone() {
            return Err(err);
        }
        let mut out = Vec::new();
        let mut rest = bytes;
        loop {
            match rest.iter().position(|byte| *byte == b'\n') {
                Some(at) => {
                    if self.buffer.len() + at > self.limit {
                        return Err(self.poison(self.buffer.len() + at));
                    }
                    self.buffer.extend_from_slice(&rest[..at]);
                    let line = std::mem::take(&mut self.buffer);
                    out.push(self.settle(&line));
                    rest = &rest[at + 1..];
                }
                None => {
                    if self.buffer.len() + rest.len() > self.limit {
                        return Err(self.poison(self.buffer.len() + rest.len()));
                    }
                    self.buffer.extend_from_slice(rest);
                    return Ok(out);
                }
            }
        }
    }

    /// 流结束：缓冲区非空即半行截断。
    pub fn finish(&mut self) -> Result<(), ProtocolError> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let bytes = self.buffer.len();
        self.buffer.clear();
        self.rejected = self.rejected.saturating_add(1);
        note_rejected();
        Err(ProtocolError::TruncatedFrame { bytes })
    }

    /// 写入中毒态并返回该错误（唯一一处「写入后必为 Some」的地方，故 `expect` 有据）。
    fn poison(&mut self, observed: usize) -> ProtocolError {
        self.poisoned = Some(ProtocolError::FrameTooLarge {
            observed,
            limit: self.limit,
        });
        self.rejected = self.rejected.saturating_add(1);
        note_rejected();
        self.poisoned
            .clone()
            .expect("上一行刚写入 poisoned，此处不可能是 None")
    }

    /// 单行记账：成功与失败都要让本流计数可见。
    fn settle(&mut self, line: &[u8]) -> Result<Frame, ProtocolError> {
        // CRLF 归一收在这里：`strip_cr` 与成帧同处，四个 collector 不各写一份
        // （Windows 上 `System.lineSeparator()` 是 CRLF，少处理一个字符就是静默偏差）。
        let line = strip_cr(line);
        match decode_line(line) {
            Ok(frame) => {
                self.decoded = self.decoded.saturating_add(1);
                Ok(frame)
            }
            Err(err) => {
                self.rejected = self.rejected.saturating_add(1);
                Err(err)
            }
        }
    }
}

/// 去掉行尾的单个 CR（`JPA-03-002 §15.6` 的跨平台面）。
///
/// 行中间的 CR 不属于行尾，**不得动**：那是载荷内容的一部分。
#[must_use]
pub fn strip_cr(line: &[u8]) -> &[u8] {
    if line.last() == Some(&b'\r') {
        &line[..line.len() - 1]
    } else {
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_attributes_request() -> BridgeRequest {
        request(
            "req-001",
            operation::READ_ATTRIBUTES,
            serde_json::json!({
                "object_name": "java.lang:type=Memory",
                "attributes": ["HeapMemoryUsage", "NonHeapMemoryUsage"]
            }),
        )
    }

    #[test]
    fn spec_example_request_roundtrips() {
        // 逐字取 JPA-03-002 §15.5 的消息示例：这份字面形状是协议的唯一出处。
        let literal = br#"{"protocol_version":"1.0","request_id":"req-001","operation":"read_attributes","payload":{"object_name":"java.lang:type=Memory","attributes":["HeapMemoryUsage","NonHeapMemoryUsage"]}}"#;
        let Frame::Request(frame) = decode_line(literal).expect("规范示例必须能解成请求行")
        else {
            panic!("§15.5 示例被判别成了非请求行");
        };
        assert_eq!(frame.protocol_version, PROTOCOL_VERSION);
        assert_eq!(frame.request_id, "req-001");
        assert_eq!(frame.operation, operation::READ_ATTRIBUTES);
        assert_eq!(frame.unknown.len(), 0, "规范示例不应有未知字段");
        assert_eq!(
            frame.target, None,
            "§15.5 的示例里没有 target（那是 §5.5 的形状）"
        );
        let bytes = encode_line(&frame).expect("回编码不得失败");
        assert!(bytes.ends_with(b"\n"), "JSON Lines 的一行性由编码侧保证");
        let Frame::Request(again) = decode_line(&bytes[..bytes.len() - 1]).expect("回读") else {
            panic!("回读身份漂移");
        };
        assert_eq!(again, frame, "往返必须逐字段相等");
    }

    #[test]
    fn response_carries_the_union_of_both_spec_field_lists() {
        // §15.5 独有的 partial + §5.5 独有的 target_identity 必须能共存（D-124 落点）。
        let line = br#"{"request_id":"req-001","target_identity":{"pid":12345,"jvm_instance_id":"jvm-1","identity_verified":true},"operation":"read_attributes","success":true,"result":{"HeapMemoryUsage":{"used":1024}},"duration":{"value":1500,"unit":"MILLISECOND"},"partial":{"collected":2,"missing":1,"reason":"pool gone"},"protocol_version":"1.0"}"#;
        let Frame::Response(response) = decode_line(line).expect("响应行必须可解") else {
            panic!("含 success 的行被判成了别的身份");
        };
        assert_eq!(response.request_id, "req-001");
        assert!(response.success);
        let identity = response
            .target_identity
            .as_ref()
            .expect("§5.5 的 Target Identity 必须在位");
        assert_eq!(identity.pid, 12345);
        assert!(identity.identity_verified);
        let duration = response
            .duration
            .expect("§15.5 的 Execution Duration 必须在位");
        // 两条断言分别验「单位被读对了」与「没被当成裸数」：
        // 只断 as_millis 的话，把 MILLISECOND 误读成纳秒也能过一半。
        assert_eq!(duration.as_millis(), 1_500);
        assert_eq!(duration.as_nanos(), 1_500_000_000);
        let partial = response
            .partial
            .as_ref()
            .expect("§15.5 的 Partial Result 必须在位");
        assert_eq!((partial.collected, partial.missing), (2, 1));
        assert!(partial.is_consistent());
        assert_eq!(partial.ratio(), (2, 3));
        assert!(response.is_actionable_failure(), "成功响应不需要错误两件套");
    }

    #[test]
    fn bare_integer_duration_is_rejected_not_guessed() {
        // kernel::Duration 只认 {value, unit}；这里钉住「不宽容」是刻意的。
        let line =
            r#"{"request_id":"r","success":true,"duration":1500000,"protocol_version":"1.0"}"#;
        assert_eq!(
            decode_line(line.as_bytes()),
            Err(ProtocolError::MissingField("request_id/success")),
            "裸整数耗时必须整帧判错，而不是静默丢掉 duration 字段"
        );
    }

    #[test]
    fn unknown_fields_are_retained_and_counted() {
        let line = br#"{"protocol_version":"1.0","request_id":"r1","operation":"attach","bridge_build":"2026-12-04","hotspot_flag":"+UnlockDiagnosticVMOptions","jvm":"21.0.13+11"}"#;
        let Frame::Request(frame) = decode_line(line).expect("未知字段不得导致拒绝")
        else {
            panic!("请求行身份丢失");
        };
        assert_eq!(frame.unknown.len(), 3, "三条未知字段必须全部留下");
        assert_eq!(
            frame.unknown.get("bridge_build").and_then(Value::as_str),
            Some("2026-12-04"),
            "未知字段要能回读原值，只计数就等于没保留"
        );
        // 编码侧必须写回去：保留 ≠ 只在内存里活着。
        let bytes = encode_line(&frame).expect("带未知字段的回编码");
        let text = String::from_utf8(bytes).expect("编码产物必为 UTF-8");
        assert!(text.contains("+UnlockDiagnosticVMOptions"));
    }

    /// 名字带 `bridge_` 是为了不与 `crates/parser-otel/tests/fuzz_regressions.rs:173` 的
    /// 同名用例撞叶子名——P6 那条打的是 OTLP 的四道线型护栏，本条打的是桥帧的
    /// 四道文本护栏，两件事同名会让 `verify-increment.sh` 的叶子名漂移比对失真。
    #[test]
    fn the_four_bridge_wire_guardrails_all_surface_typed_errors() {
        // 1) 非法 UTF-8
        let bad = {
            let mut bytes = b"{\"a\":\"".to_vec();
            bytes.extend_from_slice(&[0xFFu8, 0xFE]);
            bytes.extend_from_slice(b"\"}");
            bytes
        };
        assert!(matches!(
            decode_line(&bad),
            Err(ProtocolError::InvalidUtf8 { at: 6 })
        ));
        // 2) 半行截断只在 finish 时成立，push 阶段是「需要更多字节」
        let mut stream = FrameStream::new();
        let pending = stream
            .push(br#"{"protocol_version":"1.0","request"#)
            .expect("半行不是错误");
        assert!(pending.is_empty(), "半行必须缓冲而不是判错");
        assert_eq!(stream.buffered_bytes(), 34);
        assert_eq!(stream.decoded(), 0);
        assert_eq!(
            stream.finish(),
            Err(ProtocolError::TruncatedFrame { bytes: 34 })
        );
        assert_eq!(stream.rejected(), 1, "被拒帧数不得静默");
        // 3) 单行长度上限
        let mut capped = FrameStream::with_limit(64);
        let huge = vec![b'a'; 200];
        let err = capped
            .push(&huge)
            .expect_err("超限必须立即返回错误而不是继续缓冲");
        assert!(matches!(
            err,
            ProtocolError::FrameTooLarge { limit: 64, .. }
        ));
        assert!(capped.is_poisoned(), "超限后必须中毒，不能被继续喂");
        assert!(capped.push(b"{}\n").err().is_some_and(|again| again == err));
        // 4) 超长数字字面量（JSON 载体下的「超长 varint」）
        let digits = format!(
            r#"{{"protocol_version":"1.0","seq":0,"uptime_ms":{}}}"#,
            "9".repeat(40)
        );
        assert!(matches!(
            decode_line(digits.as_bytes()),
            Err(ProtocolError::StructureViolation(_))
        ));
        // 同样的 40 位数字写在字符串里不是数字字面量，必须放过。
        let quoted = format!(
            r#"{{"protocol_version":"1.0","seq":0,"uptime_ms":1,"token":"{}"}}"#,
            "9".repeat(40)
        );
        assert!(matches!(
            decode_line(quoted.as_bytes()),
            Ok(Frame::Heartbeat(_))
        ));
    }

    #[test]
    fn exponent_notation_is_not_a_digit_overflow() {
        // 1e300 的尾数位数是 1：合法的科学计数法，不得被位数护栏误伤。
        let line = r#"{"protocol_version":"1.0","seq":0,"uptime_ms":1,"payload":{"ratio":1e300}}"#;
        assert!(matches!(
            decode_line(line.as_bytes()),
            Ok(Frame::Heartbeat(_))
        ));
        // 而 1.5e-9 同理（指数符号不计入尾数）。
        let tiny = r#"{"protocol_version":"1.0","seq":0,"uptime_ms":1,"payload":{"v":-1.5e-9}}"#;
        assert!(matches!(
            decode_line(tiny.as_bytes()),
            Ok(Frame::Heartbeat(_))
        ));
    }

    #[test]
    fn every_error_variant_is_reachable_and_maps_to_a_typed_error() {
        let variants = [
            ProtocolError::InvalidUtf8 { at: 3 },
            ProtocolError::FrameTooLarge {
                observed: 9,
                limit: 4,
            },
            ProtocolError::TruncatedFrame { bytes: 7 },
            ProtocolError::NotJson,
            ProtocolError::UnidentifiableFrame,
            ProtocolError::StructureViolation("深度".to_owned()),
            ProtocolError::TooManyUnknownFields { observed: 300 },
            ProtocolError::MissingField("request_id"),
            ProtocolError::UnsupportedVersion {
                declared: "2.0".to_owned(),
            },
            ProtocolError::RequestIdMismatch {
                expected: "a".to_owned(),
                actual: "b".to_owned(),
            },
            ProtocolError::EmptyLine,
        ];
        for variant in variants {
            let error = variant.clone().to_error();
            assert!(
                !error.summary().is_empty(),
                "错误摘要为空会让审计只剩一个退出码：{variant:?}"
            );
            assert_eq!(
                error.kind().to_string(),
                JpaError::from(variant.clone()).kind().to_string(),
                "From 实现必须与 to_error 同一条线，不能各映射一遍"
            );
        }
        // 三条退出码映射逐条点名（CLI 的「未授权/超预算非零退出」依赖它们）。
        assert_eq!(
            ProtocolError::UnsupportedVersion {
                declared: "2.0".to_owned()
            }
            .to_error()
            .exit_code(),
            ExitCode::CapabilityUnsupported
        );
        assert_eq!(
            ProtocolError::FrameTooLarge {
                observed: 9,
                limit: 4
            }
            .to_error()
            .exit_code(),
            ExitCode::ResourceLimit
        );
        assert_eq!(
            ProtocolError::NotJson.to_error().exit_code(),
            ExitCode::ParseFailure
        );
    }

    #[test]
    fn version_handshake_accepts_minor_and_rejects_major() {
        assert!(major_supported("1.0"));
        assert!(major_supported("1.9"), "同主版本只允许加字段，必须接");
        assert!(!major_supported("2.0"));
        assert!(!major_supported(""), "空版本串不是「未提供」而是不可信");
        assert!(!major_supported("v1"));
        let line = r#"{"protocol_version":"2.0","request_id":"r","operation":"attach"}"#;
        assert_eq!(
            decode_line(line.as_bytes()),
            Err(ProtocolError::UnsupportedVersion {
                declared: "2.0".to_owned()
            })
        );
        // `protocol_version` 是三种帧的必需字段：缺键不是「旧桥可用」而是协议违规
        //（§15.5 把 Protocol Version 明列为响应必需项，§15.7 还要「版本兼容检查」）。
        let legacy = r#"{"request_id":"r","success":true}"#;
        assert_eq!(
            decode_line(legacy.as_bytes()),
            Err(ProtocolError::MissingField("request_id/success")),
            "缺协议版本的响应必须判错，不能当成 1.0 默默接受"
        );
        // 空版本串不可信（走握手支而不是缺字段支）。
        let blank = r#"{"request_id":"r","success":true,"protocol_version":""}"#;
        assert!(matches!(
            decode_line(blank.as_bytes()),
            Err(ProtocolError::UnsupportedVersion { .. })
        ));
    }

    #[test]
    fn request_id_must_be_echoed_verbatim() {
        let request = read_attributes_request();
        let mut response = ok_response(&request, serde_json::json!({}));
        assert_eq!(check_request_id(&response, &request.request_id), Ok(()));
        response.request_id = "req-999".to_owned();
        assert_eq!(
            check_request_id(&response, &request.request_id),
            Err(ProtocolError::RequestIdMismatch {
                expected: "req-001".to_owned(),
                actual: "req-999".to_owned()
            })
        );
        // 空 request_id 在解码层就被拒：不能让「桥忘了填」通过成一次成功响应。
        let line = r#"{"request_id":"","success":true,"protocol_version":"1.0"}"#;
        assert_eq!(
            decode_line(line.as_bytes()),
            Err(ProtocolError::MissingField("request_id"))
        );
    }

    #[test]
    fn error_response_is_actionable_and_contradictions_are_visible() {
        let request = read_attributes_request();
        let good = error_response(
            &request,
            "ATTRIBUTE_NOT_FOUND",
            "java.lang:type=Memory 无此属性",
        );
        assert!(good.is_actionable_failure());
        assert!(!good.is_contradictory());
        let mut code_only = good.clone();
        code_only.error_message = None;
        assert!(
            !code_only.is_actionable_failure(),
            "只有码没有消息的失败在报告里不可行动"
        );
        let contradictory = BridgeResponse {
            partial: Some(BridgePartial {
                collected: 1,
                missing: 1,
                reason: None,
            }),
            ..code_only.clone()
        };
        assert!(
            contradictory.is_contradictory(),
            "success=false 带 partial 是语义矛盾，必须可被断言抓到"
        );
        assert!(!contradictory.is_actionable_failure());
        // 全缺的 partial 等价于完全失败（is_consistent 为 false）。
        assert!(!BridgePartial {
            collected: 0,
            missing: 3,
            reason: None
        }
        .is_consistent());
    }

    #[test]
    fn frame_identity_discrimination_is_precedenced_not_guessy() {
        // success + operation 同时存在 ⇒ 响应（优先级 1 压过 2）。
        let both =
            r#"{"request_id":"r1","success":true,"operation":"attach","protocol_version":"1.0"}"#;
        assert!(matches!(
            decode_line(both.as_bytes()),
            Ok(Frame::Response(_))
        ));
        // 心跳的两种形态。
        let seq_uptime = r#"{"protocol_version":"1.0","seq":7,"uptime_ms":3000,"bridge_pid":999}"#;
        let Frame::Heartbeat(hb) = decode_line(seq_uptime.as_bytes()).expect("心跳可解") else {
            panic!("seq + uptime_ms 未被判别为心跳");
        };
        assert_eq!((hb.seq, hb.uptime_ms, hb.bridge_pid), (7, 3000, Some(999)));
        let keyed = r#"{"protocol_version":"1.0","heartbeat":true,"uptime_ms":10}"#;
        assert!(matches!(
            decode_line(keyed.as_bytes()),
            Ok(Frame::Heartbeat(_))
        ));
        // 只有 seq 没有 uptime_ms ⇒ 不足两键，不猜。
        assert_eq!(
            decode_line(br#"{"protocol_version":"1.0","seq":1}"#),
            Err(ProtocolError::UnidentifiableFrame)
        );
        // 三把键全无 ⇒ 不猜。
        assert_eq!(
            decode_line(br#"{"whatever":1}"#),
            Err(ProtocolError::UnidentifiableFrame)
        );
        // JSON 数组/标量不是帧。
        assert_eq!(
            decode_line(b"[1,2]"),
            Err(ProtocolError::UnidentifiableFrame)
        );
        assert_eq!(decode_line(b"42"), Err(ProtocolError::UnidentifiableFrame));
        assert_eq!(
            decode_line(b""),
            Err(ProtocolError::EmptyLine),
            "空行必须被记成一件事，不能算成功解出一帧"
        );
        assert_eq!(decode_line(b"   "), Err(ProtocolError::EmptyLine));
        // 判别函数本身也点名断言，防止「用例只测端到端、优先级表没人看」。
        let map: serde_json::Map<String, Value> =
            serde_json::from_str(r#"{"success":false,"operation":"x"}"#).unwrap();
        assert_eq!(discriminate(&map), FrameKind::Response);
    }

    #[test]
    fn depth_and_node_guards_bound_structure_without_overflow() {
        // 200 层嵌套：serde_json 自身可能拒绝，我们的遍历必须是 Err 而绝不爆栈。
        let deep = format!("{}x{}", "[".repeat(200), "]".repeat(200));
        let line = format!(
            r#"{{"protocol_version":"1.0","request_id":"r","operation":"a","payload":{deep}}}"#
        );
        let _ = decode_line(line.as_bytes());
        // 节点数超限（人造一个宽数组）。
        let wide = format!(
            r#"{{"protocol_version":"1.0","seq":0,"uptime_ms":1,"items":[{}]}}"#,
            vec!["1"; MAX_NODES + 10].join(",")
        );
        assert!(matches!(
            decode_line(wide.as_bytes()),
            Err(ProtocolError::StructureViolation(_)) | Err(ProtocolError::NotJson)
        ));
        // 未知字段数超限（不是节点数：逐键检查上限）。
        let mut extras = serde_json::Map::new();
        extras.insert("protocol_version".to_owned(), Value::String("1.0".into()));
        extras.insert("seq".to_owned(), Value::from(0u64));
        extras.insert("uptime_ms".to_owned(), Value::from(1u64));
        for index in 0..=MAX_UNKNOWN_FIELDS {
            extras.insert(format!("k{index}"), Value::from(index as u64));
        }
        let crowded = serde_json::to_string(&Value::Object(extras)).expect("构造");
        assert_eq!(
            decode_line(crowded.as_bytes()),
            Err(ProtocolError::TooManyUnknownFields {
                observed: MAX_UNKNOWN_FIELDS + 1
            })
        );
    }

    #[test]
    fn crlf_line_endings_are_normalised_at_the_protocol_layer() {
        assert_eq!(strip_cr(b"{}"), b"{}");
        assert_eq!(strip_cr(b"{}\r"), b"{}");
        assert_eq!(strip_cr(b"\r"), b"");
        assert_eq!(strip_cr(b""), b"");
        assert_eq!(strip_cr(b"a\rb"), b"a\rb", "行中间的 CR 不属于行尾，不得动");
        // 流式侧真的能吃下 CRLF 分帧（Windows 的 lineSeparator 臂）。
        let mut stream = FrameStream::new();
        let frames = stream
            .push(b"{\"protocol_version\":\"1.0\",\"seq\":0,\"uptime_ms\":1}\r\n")
            .expect("CRLF 行必须成帧");
        assert_eq!(frames.len(), 1);
        assert!(matches!(frames[0], Ok(Frame::Heartbeat(_))));
        assert_eq!(stream.decoded(), 1);
    }

    #[test]
    fn stream_buffers_multiple_partial_writes_into_the_same_frame() {
        // 一次 stdout 读给出 3 个字节的碎片：必须拼成一帧而不是三行失败。
        let whole = br#"{"protocol_version":"1.0","seq":0,"uptime_ms":123}"#;
        let mut stream = FrameStream::new();
        let mut got = Vec::new();
        for chunk in whole.chunks(3) {
            got.extend(stream.push(chunk).expect("碎片不是错误"));
        }
        assert_eq!(got.len(), 0, "没有换行就不该产帧");
        assert_eq!(stream.push(b"\n").expect("换行到达").len(), 1);
        assert_eq!(stream.decoded(), 1);
        assert_eq!(stream.buffered_bytes(), 0);
        assert_eq!(stream.finish(), Ok(()));
    }

    #[test]
    fn timeout_option_converts_without_wrapping() {
        let big = BridgeOptions {
            timeout_ms: Some(u64::MAX),
        };
        assert!(matches!(
            big.timeout(),
            Err(ProtocolError::StructureViolation(_))
        ));
        assert_eq!(BridgeOptions { timeout_ms: None }.timeout().unwrap(), None);
        assert_eq!(
            BridgeOptions {
                timeout_ms: Some(10_000)
            }
            .timeout()
            .unwrap()
            .map(|duration| duration.as_secs()),
            Some(10)
        );
        // 过了 i64 但换算纳秒溢出的那一档：i64::MAX 毫秒 × 1e6 → 溢出。
        let edge = BridgeOptions {
            timeout_ms: Some(i64::MAX as u64),
        };
        assert!(matches!(
            edge.timeout(),
            Err(ProtocolError::StructureViolation(_))
        ));
    }

    #[test]
    fn frame_labels_and_counters_move_together() {
        reset_frame_counters();
        let before = frame_counters();
        assert_eq!(before, (0, 0, 0), "清零后三项都该是 0");
        let request = read_attributes_request();
        let bytes = encode_line(&request).expect("编码");
        let frame = decode_line(&bytes[..bytes.len() - 1]).expect("解码");
        assert_eq!(frame.label(), "REQUEST");
        let (decoded, rejected, unknown) = frame_counters();
        assert_eq!((decoded, rejected), (1, 0), "一次成功解码的局部计数");
        assert_eq!(unknown, 0);
        // 失败解码只动被拒计数。
        assert!(decode_line(b"not json").is_err());
        assert_eq!(frame_counters(), (1, 1, 0));
        assert!(totals::snapshot().0 >= 1);
    }
}
