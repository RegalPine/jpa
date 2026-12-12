//! Attach 通道编排（`JPA-03-004 §5.3/§5.4` 的职责分界 + `§4.2~§4.5` 会话模型 +
//! `§6.3/§6.4` Agent 加载前置 + `§8.4/§8.5` 操作白名单与命令执行限制；
//! 计划 §Stage 5 的 WP-P7-004）。
//!
//! # 职责分界（§5.3 九条 vs §5.4 十条）
//!
//! `VirtualMachine.attach/detach/getAgentProperties/loadAgent/startLocalManagementAgent`
//! 这五个 JDK API **只能住在 Java 侧**（`java/com/jpa/bridge/AttachBridge.java`），
//! 因为它们要求桥与目标在**同一台机器的同一个 attach 命名空间**里，且 JDK 8 还要
//! `lib/tools.jar`。本模块做的是 §5.4 里属于 collector 的四件事：目标身份管理
//! （§5.5 末句的二次校验入口）、操作策略（§8.4 白名单）、Bridge 生命周期编排、
//! 数据接收。§5.4 其余六条（诊断任务管理、权限授权、资源预算、审计、诊断结果管理）
//! 分别住在 `jpa-task` / `jpa-security` / [`jpa_collector_core::budget`] /
//! `jpa-audit` / `crates/diagnostics`——**不在本 crate**，理由见 Cargo.toml 的禁边。
//!
//! # 四条不能靠「顺手写一下」绕过的纪律
//!
//! 1. **未知操作默认拒绝**（§8.4 末句）。本模块对不在 [`ALLOWED`] 里的操作名
//!    **根本不发请求**——把拒绝交给桥去判等于承认我们能构造出越权请求。
//! 2. **六类「任意」能力一个都不提供**（§8.5）：任意 Shell、任意 Java 代码、任意
//!    DiagnosticCommand、任意 MBean Operation、任意 Agent 加载、任意 JVM 参数修改。
//!    [`forbidden`] 把这六条命名出来，用例 `the_dispatch_table_offers_none_of_the_forbidden_capabilities`
//!    同时核对 Rust 白名单与 Java 源，防止将来加操作时只在一侧开口子。
//! 3. **Detach 失败不得伪装成成功**（§4.4 第 6 条）。[`AttachBridge::detach`] 失败会把
//!    会话落到 `DetachFailed` 并保留错误；而 `DetachFailed` 在
//!    [`jpa_collector_core::contract::SessionState::is_success`] 里是 `false`。
//! 4. **PID 只是寻址值，不是身份**（§5.5 末句 + §4.4 第 2 条）。会话一经绑定就不许
//!    换目标；桥回执里的 `target_pid` 与会话不符时本模块**判失败而不是改会话**——
//!    静默切换目标 PID 是 §4.4 明令禁止的，而 PID 复用让它真实可发生。
//!
//! # 两处口径（登记为 D-154 / D-155）
//!
//! - **D-154 自 attach 不交付**：`com.sun.tools.attach.VirtualMachine.attach(pid)` 支持
//!   自 attach（用 `VirtualMachine.attach(String.valueOf(pid))` 挂自己），但 JPA 是**外部
//!   进程**（JPA-ADR-003 D2、§1.4 非目标），桥宿主 JVM 与目标 JVM 必然不同，故本模块
//!   **不提供** `self_attach` 操作，也不为它留扩展位。计划 §Stage 5 明写「自 attach
//!   不需要」，这里把它写成**类型上装不出来**：[`operation`] 里没有该常量。
//! - **D-155 Agent 加载的授权事实由调用方注入**：§6.3 流程的第二、三步（Authorization、
//!   Agent Artifact Verification）需要 `jpa-security` 的 `Approval`/`IssuedToken`，而
//!   collector 层不得依赖 `security`（计划 §Stage 1 依赖表）。故 [`AgentArtifact`] 接受
//!   一个**已由上层判定**的 `approved` 位 + 校验事实，本模块只保证「未验证就不发请求」，
//!   不自己签发授权。真正的授权接线在 Stage 7 `diagnostics::policy::authorization`。

use std::collections::BTreeMap;
use std::path::PathBuf;

use jpa_collector_core::contract::{
    BridgeId, CollectionResult, CollectionSession, SessionError, SessionState,
};
use jpa_collector_core::lifecycle;
use jpa_collector_core::protocol::{self, BridgeRequest, BridgeResponse};
use jpa_kernel::{Duration, JpaError, Timestamp};

use crate::identity::{ConfirmationVerdict, TargetConfirmation};

// ───────────────────── 操作白名单（与 Java 分派表逐字对齐）─────────────────────

/// 请求行的 `operation` 取值（§8.4「所有操作都必须进入统一 Operation Registry」在
/// collector 侧的最小落点）。
///
/// 与 `AttachBridge.java` 的 `OP_*` 分派表是**同一份事实的两处写法**，由用例
/// `operation_names_match_the_java_dispatch_table` 拿 Java 源字面量交叉核对。
/// 每个值都必须能让 Java 侧拼出 `OP_<大写>` 常量名——这是命名纪律而不是巧合，
/// 因为交叉核对用例就是按 `format!("OP_{}", name.to_ascii_uppercase())` 反查分派条件的。
pub mod operation {
    /// 存活探测（同时是心跳的应答）
    pub const PING: &str = "ping";
    /// 握手：回桥宿主 JVM 与目标身份事实，供 §5.5 二次校验
    pub const GET_INFO: &str = "get_info";
    /// `VirtualMachine.attach`（§5.3 第 2 条）
    pub const ATTACH: &str = "attach";
    /// `VirtualMachine.detach`（§5.3 第 7 条）
    pub const DETACH: &str = "detach";
    /// `VirtualMachine.getAgentProperties`（§5.3 第 6 条）
    pub const GET_AGENT_PROPERTIES: &str = "get_agent_properties";
    /// `VirtualMachine.loadAgent`（§5.3 第 4 条，受 §6.4 约束）
    pub const LOAD_AGENT: &str = "load_agent";
    /// `ManagementAgent.startLocal()`（§5.3 第 2 条的派生能力，JMX 本地连接器前置）
    pub const START_LOCAL_MANAGEMENT_AGENT: &str = "start_local_management_agent";
    /// `VirtualMachine.list()`（§5.3 第 1 条 JVM 进程发现的 attach 臂）
    ///
    /// 与 [`crate::discovery`] 的 `ps` / `jps` / `/proc` 臂互为**交叉核对**：只靠外部
    /// 命令会把「attach 命名空间里可见但 ps 看不列」的容器内 JVM 读成不存在。
    pub const LIST_JVMS: &str = "list_jvms";
    /// `VirtualMachine.getSystemProperties`（§5.3 第 5 条）
    ///
    /// 只读。与 [`crate::identity`] 的分量组配套：`java.vm.name` / `jvmci` 一类特征是
    /// §3.3「不能仅凭进程名含 java」里最便宜的一条直接证据。
    pub const GET_SYSTEM_PROPERTIES: &str = "get_system_properties";
    /// 结束桥进程（§5.3 第 8 条异常处理后的收尾）
    pub const SHUTDOWN: &str = "shutdown";
}

/// 白名单全表（§8.4）。顺序即桥侧建议的处理顺序，不作排序依据。
///
/// 十条与 `AttachBridge.java` 的 `OP_*` 字面量逐字对齐，由用例
/// `operation_names_match_the_java_dispatch_table` 钉住——两侧不一致的后果不是编译不过，
/// 而是「Rust 以为能发的操作到了桥上变成 UNKNOWN_OPERATION」。
pub const ALLOWED: [&str; 10] = [
    operation::PING,
    operation::GET_INFO,
    operation::LIST_JVMS,
    operation::ATTACH,
    operation::DETACH,
    operation::GET_AGENT_PROPERTIES,
    operation::GET_SYSTEM_PROPERTIES,
    operation::LOAD_AGENT,
    operation::START_LOCAL_MANAGEMENT_AGENT,
    operation::SHUTDOWN,
];

/// §8.5 明令「不得默认开放」的六类任意能力。
///
/// 这里命名出来只为一件事：**让「加了个方便的操作」变成一次显式的红线触碰**。
/// 六个名字都不会出现在 [`ALLOWED`] 里，也不会出现在 `AttachBridge.java` 里（用例
/// 双向核对）。将来若要支持其中某条，§8.5 末句要求「通过明确的插件或操作契约注册，
/// 并纳入权限与审计体系」——那是 `diagnostics` + `security` 的活，不是往本表加一行。
pub mod forbidden {
    /// 任意 Shell 命令执行
    pub const ANY_SHELL_COMMAND: &str = "shell";
    /// 任意 Java 代码执行
    pub const ANY_JAVA_CODE: &str = "exec_java";
    /// 任意 DiagnosticCommand（`com.sun.management.DiagnosticCommandMBean` 直通）
    pub const ANY_DIAGNOSTIC_COMMAND: &str = "diagnostic_command";
    /// 任意 MBean Operation
    pub const ANY_MBEAN_OPERATION: &str = "invoke_mbean";
    /// 任意 Agent 加载（未经 §6.4 验证的 JAR / dylib）
    pub const ANY_AGENT_LOAD: &str = "load_any_agent";
    /// 任意 JVM 参数修改
    pub const ANY_JVM_PARAMETER_CHANGE: &str = "set_jvm_flag";
}

/// 六条禁止的全表。
pub const FORBIDDEN: [&str; 6] = [
    forbidden::ANY_SHELL_COMMAND,
    forbidden::ANY_JAVA_CODE,
    forbidden::ANY_DIAGNOSTIC_COMMAND,
    forbidden::ANY_MBEAN_OPERATION,
    forbidden::ANY_AGENT_LOAD,
    forbidden::ANY_JVM_PARAMETER_CHANGE,
];

/// 是否在白名单内（§8.4「未知操作默认拒绝」的判定入口）。
#[must_use]
pub fn is_allowed(operation: &str) -> bool {
    ALLOWED.contains(&operation)
}

/// 桥的主类（进 `collector-core::bridge::BridgeSpec::main_class`）。
///
/// 与用例 `operation_names_match_the_java_dispatch_table` 里 `include_str!` 的路径必须
/// 指向同一个类：改包名不改这里，症状是「真跑时桥起不来而 CI 全绿」。
pub const MAIN_CLASS: &str = "com.jpa.bridge.AttachBridge";

// ───────────────────────────── 传输层 ─────────────────────────────

/// 一问一答的 attach 桥传输（由 [`jpa_collector_core::bridge`] 的进程监督实现）。
///
/// 抽象的理由与 `collector-jmx::bridge::BridgeTransport` 完全同源：**门禁必须在没有
/// JDK 的机器上全绿**（计划 §Stage 9.1「用录制夹具与假 bridge」），且 §4.3 的每一次
/// 状态迁移、§4.4 的每一条例外形状都要能被确定性触发。
pub trait AttachTransport {
    /// 发一次请求并等响应（超时由 [`AttachTimeouts`] 决定，实现方负责打断）。
    fn exchange(&mut self, request: &BridgeRequest) -> Result<BridgeResponse, JpaError>;
}

/// 用闭包适配（假桥的主要用法）。
impl<F> AttachTransport for F
where
    F: FnMut(&BridgeRequest) -> Result<BridgeResponse, JpaError>,
{
    fn exchange(&mut self, request: &BridgeRequest) -> Result<BridgeResponse, JpaError> {
        self(request)
    }
}

// ───────────────────────────── 超时（§4.4 第 5 条）─────────────────────────────

/// 三类超时。缺任一类的后果不同，故不做成一个 `timeout` 字段。
///
/// `detach` 单独存在是因为 §4.4 第 3 条「Attach 完成后应尽快 Detach」：detach 没有
/// 自己的超时，一个挂住的 detach 会把会话永远停在 `DETACHING`，而那个状态**不是**
/// 异常收尾态（`terminate` 不认它），于是既不能记成功也不能记失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttachTimeouts {
    /// attach 建连超时
    pub attach: Duration,
    /// 单次操作执行超时
    pub operation: Duration,
    /// detach 超时
    pub detach: Duration,
}

impl AttachTimeouts {
    /// 默认值（§4.4 第 5 条「超时操作应进入受控终止流程」的受控时长）。
    ///
    /// 用 `from_nanos` 而不是 `from_millis(...).unwrap()`：后者在 `const fn` 里不可用，
    /// 而把默认值写成运行期 `Result` 展开会让「默认超时」这一件事带上失败可能。
    #[must_use]
    pub const fn defaults() -> Self {
        Self {
            attach: Duration::from_nanos(10_000_000_000),
            operation: Duration::from_nanos(15_000_000_000),
            detach: Duration::from_nanos(5_000_000_000),
        }
    }

    /// 校验：三类都必须为正（0 = 「立即超时」而不是「不限制」，后者不可接受）。
    pub fn validate(&self) -> Result<(), JpaError> {
        for (name, value) in [
            ("attach", self.attach),
            ("operation", self.operation),
            ("detach", self.detach),
        ] {
            if value.is_zero() || value.is_negative() {
                return Err(JpaError::invalid_input(format!(
                    "{name} 超时为 {value:?}：非正值等于禁止该操作，不是不限制"
                ))
                .with_module("jpa-collector-attach::attach")
                .with_operation("validate_timeouts"));
            }
        }
        Ok(())
    }

    /// 毫秒数（进请求行的 `options.timeout_ms`）。
    ///
    /// 不是 `const fn`：kernel `Duration::as_millis()` 返回 `i64`，负值要夹到 0，
    /// 而 `Ord::max` 在 const 上下文尚未稳定。
    #[must_use]
    pub fn millis(value: Duration) -> u64 {
        value.as_millis().max(0) as u64
    }
}

impl Default for AttachTimeouts {
    fn default() -> Self {
        Self::defaults()
    }
}

// ───────────────────────── 拒绝分类（§2.4 + D-153）─────────────────────────

/// Attach 被拒的原因。
///
/// 四类必须分开，因为**可行动建议完全不同**：`DisabledByTarget` 要改目标 JVM 参数、
/// `PermissionDenied` 要换运行用户、`TargetGone` 要重选目标、`NotSupported` 要换 JDK 臂。
/// 压成一类就等于给出一条随机建议。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachDenial {
    /// 目标设置了 `-XX:+DisableAttachMechanism`（计划 §Stage 5：报错**原样映射**）
    DisabledByTarget(String),
    /// 真拿到权限错误（`EACCES` / `Operation not permitted`）
    PermissionDenied(String),
    /// 目标进程已退出或 PID 不存在
    TargetGone(String),
    /// 该 JDK 臂不提供 attach（看不到 `com.sun.tools.attach`）
    NotSupported(String),
    /// PID 是一台**活着但不可 attach 的进程**（交错了对象，不是目标禁用了 attach）。
    ///
    /// 为什么必须与 [`AttachDenial::DisabledByTarget`] 分开（⇒ D-163）：
    /// `Unable to open socket file: target process not responding or HotSpot VM not loaded`
    /// 这句在 Linux HotSpot 上是「目标禁用了 attach」的标准输出，而本机 macOS JDK 8u202
    /// 实测它出现在「PID 是一台 `sleep`」上（两代 JDK 各跑一次，见 POC-13 四臂报告）。
    /// 同一串文本两种归因 ⇒ 只能靠**不走 attach 的旁证**（`ps` 的存活与命令行旗标）分开，
    /// 文本本身不足以定因。无旁证时保留 Linux 口径（见 [`classify_denial_with`]）。
    NotAttachable(String),
    /// 其它失败（不美化，保留原文）
    Other(String),
}

impl AttachDenial {
    /// 规范标签（PoC 表与报告用）。
    ///
    /// 收 `&self` 而不是 `self`：本类型带 `String` 载荷，取值语义的 `label()` 若搬走
    /// 所有权，`to_session_error()` 就再也拿不到证据原文（§5.3 第 8 条要求原样保留）。
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::DisabledByTarget(_) => "DISABLED_BY_TARGET",
            Self::PermissionDenied(_) => "PERMISSION_DENIED",
            Self::TargetGone(_) => "TARGET_GONE",
            Self::NotSupported(_) => "NOT_SUPPORTED",
            Self::NotAttachable(_) => "NOT_ATTACHABLE",
            Self::Other(_) => "OTHER",
        }
    }

    /// 证据原文（原样保留，不截断不改写：§5.3 第 8 条「Attach 异常处理」的本意是
    /// 让上层看见桥说了什么，而不是听我们复述一遍）。
    #[must_use]
    pub fn evidence(&self) -> &str {
        match self {
            Self::DisabledByTarget(text)
            | Self::PermissionDenied(text)
            | Self::TargetGone(text)
            | Self::NotSupported(text)
            | Self::NotAttachable(text)
            | Self::Other(text) => text,
        }
    }

    /// 该拒绝是否属于「重试无意义」（结构性/目标侧）而非「当前不可得」。
    #[must_use]
    pub const fn is_structural(&self) -> bool {
        matches!(
            self,
            Self::DisabledByTarget(_)
                | Self::NotSupported(_)
                // 目标交错了对象，重试一百次也不会变成一台可 attach 的 JVM。
                | Self::NotAttachable(_)
        )
    }

    /// 会话应落哪个异常收尾态（§4.3）。
    #[must_use]
    pub const fn session_state(&self) -> SessionState {
        match self {
            // 目标不在了不是「失败」：失败意味着我们做的事不对，而这里什么都没做错。
            Self::TargetGone(_) => SessionState::TargetExited,
            Self::PermissionDenied(_) | Self::DisabledByTarget(_) => SessionState::Rejected,
            // 进程还活着，不能记成 TargetExited；但它也不是「目标主动拒绝采集」——
            // 异常态集合里没有「目标不是 JVM」这一格（§4.3 的 13 态是规范闭集，不得自创），
            // 取 Rejected 的理由是它与 DisabledByTarget 同样「需人工换一个目标才能继续」。
            Self::NotAttachable(_) => SessionState::Rejected,
            Self::NotSupported(_) | Self::Other(_) => SessionState::Failed,
        }
    }

    /// 落进 [`SessionError`]（审计与报告消费的唯一形状）。
    #[must_use]
    pub fn to_session_error(&self) -> SessionError {
        SessionError {
            code: self.label().to_string(),
            message: self.evidence().to_string(),
            cancel_reason: None,
        }
    }

    /// 转统一错误（退出码语义：拒绝类走 `PolicyDenied`，不支持走 `CapabilityUnsupported`）。
    #[must_use]
    pub fn into_error(self) -> JpaError {
        let message = self.evidence().to_string();
        let error = match self {
            Self::PermissionDenied(_) => JpaError::permission_denied(message),
            Self::DisabledByTarget(_) => JpaError::permission_denied(message),
            Self::NotSupported(_) => JpaError::unsupported_version(message),
            // 交进来的 PID 这个输入本身不对（与 TargetGone 同类，都是 invalid_input）。
            Self::NotAttachable(_) => JpaError::invalid_input(message),
            // 目标不在了 = 交进来的 PID 这个输入已失效，不是我们的代码错了。
            Self::TargetGone(_) => JpaError::invalid_input(message),
            Self::Other(_) => JpaError::internal_failure(message),
        };
        error
            .with_module("jpa-collector-attach::attach")
            .with_operation(self.label())
    }
}

/// 把桥的错误码 + 消息分类成 [`AttachDenial`]（无旁证版，等价于
/// [`classify_denial_with(.., None)`](classify_denial_with)）。
#[must_use]
pub fn classify_denial(code: &str, message: &str) -> AttachDenial {
    classify_denial_with(code, message, None)
}

/// 归因所需的**非 attach 旁证**（⇒ D-163）。
///
/// 这两条事实都必须能不经 attach 拿到：存活用 `ps -p PID`（或 `kill -0`），
/// 旗标用 `ps -p PID -o args=`。`ps` 是唯一一个不需要 attach 就能读到 JVM
/// 命令行的通道，本结构就是它的两个结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DenialEvidence {
    /// 目标进程仍然存在
    pub process_alive: bool,
    /// 目标命令行里带 `-XX:+DisableAttachMechanism`
    pub disable_flag: bool,
}

/// 带旁证的拒绝归因。
///
/// 顺序即优先级，且**先看码后看文本**：桥自己的码是稳定契约，异常文本跨 JDK 版本会变。
/// 文本臂只兜底旧桥/裸异常，并且 `TargetGone` 必须先于 `DisabledByTarget` 判——
/// JDK 21 上「不存在的 PID」抛的是 `AttachNotSupportedException`（`no ready to
/// participate in attach handshake`），按 POC-02 的写法会被读成「目标禁用 attach」，
/// 那是 D-153 记录的反向建议。
///
/// `evidence` 的作用域很窄但很关键：只用来拆**跨平台歧义**的那一句
/// （`Unable to open socket file: target process not responding or HotSpot VM not loaded`
/// 在 Linux 上 = 目标禁用，在 macOS JDK 8 上 = PID 不是 JVM）。旁证不足时不翻案，
/// 保留原口径——猜一个新归因不比沿用一个错的归因更好。
#[must_use]
pub fn classify_denial_with(
    code: &str,
    message: &str,
    evidence: Option<DenialEvidence>,
) -> AttachDenial {
    let raw = format!("{code}: {message}");
    let lowered = raw.to_ascii_lowercase();
    let has = |needle: &str| lowered.contains(needle);
    let code_lower = code.to_ascii_lowercase();
    if has("eacces")
        || has("operation not permitted")
        || has("permission denied")
        || has("access is denied")
        || code_lower == "permission_denied"
    {
        return AttachDenial::PermissionDenied(raw);
    }
    if has("no such process")
        || has("process not found")
        || has("not ready to participate in attach handshake")
        || has("target pid is gone")
        || code_lower == "target_gone"
        || code_lower == "no_such_process"
    {
        return AttachDenial::TargetGone(raw);
    }
    // 「目标亲口说不支持 attach」与「目标把机制关了」是同一件事（实测两代 JDK 都是
    // `The VM does not support the attach mechanism`）；这条判据必须排在下面那个
    // `com.sun.tools.attach → NotSupported` 分枝之前，否则带类名前缀的整串消息
    // 会被读成「换个 JDK 臂」。
    let certain = has("disableattachmechanism")
        || has("attachmechanism")
        || has("does not support the attach mechanism")
        || has("attach not enabled")
        || has("attach forbidden")
        || code_lower == "disabled_by_target";
    // 只能证明「连不上」而不能证明「为什么连不上」的那些写法。
    let ambiguous = has("unable to open socket file")
        || has("not responding")
        || has("hotspot vm not loaded")
        || has("attachnotsupportedexception")
        || code_lower == "attach_disabled";
    if certain {
        return AttachDenial::DisabledByTarget(raw);
    }
    if ambiguous {
        if let Some(facts) = evidence {
            if !facts.process_alive {
                return AttachDenial::TargetGone(raw);
            }
            if !facts.disable_flag {
                return AttachDenial::NotAttachable(raw);
            }
        }
        return AttachDenial::DisabledByTarget(raw);
    }
    if has("com.sun.tools.attach")
        || has("jdk.attach")
        || has("no attach provider")
        || code_lower == "attach_unsupported"
    {
        return AttachDenial::NotSupported(raw);
    }
    AttachDenial::Other(raw)
}

// ───────────────────────────── 响应门禁 ─────────────────────────────

/// 协议/门禁层的拒绝原因（与 [`AttachDenial`] 分开的理由：这一层判的是**帧本身不可信**，
/// 而 `AttachDenial` 判的是「桥正常应答但目标拒绝了我们」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachFault {
    /// 响应没回显 request_id（§5.5 第 1 项）
    RequestIdMismatch { expected: String, observed: String },
    /// 协议主版本不符
    UnsupportedProtocol(String),
    /// `success=false` 同时带 `partial`（语义矛盾）
    ContradictoryPartial,
    /// 桥回了失败
    Denied { code: String, message: String },
    /// 成功却没带 result
    EmptyResult,
    /// 等响应时收到别的帧
    UnexpectedFrame(&'static str),
    /// 传输层本身失败（管道断、桥崩、超时）
    Transport(String),
}

impl AttachFault {
    /// 错误码（进 [`SessionError::code`]）。
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::RequestIdMismatch { .. } => "REQUEST_ID_MISMATCH",
            Self::UnsupportedProtocol(_) => "UNSUPPORTED_PROTOCOL",
            Self::ContradictoryPartial => "CONTRADICTORY_PARTIAL",
            Self::Denied { .. } => "BRIDGE_DENIED",
            Self::EmptyResult => "EMPTY_RESULT",
            Self::UnexpectedFrame(_) => "UNEXPECTED_FRAME",
            Self::Transport(_) => "BRIDGE_UNREACHABLE",
        }
    }

    /// 是否属于「桥已不可信，会话必须异常收尾」。
    #[must_use]
    pub const fn is_terminal_for_bridge(&self) -> bool {
        matches!(
            self,
            Self::Transport(_) | Self::UnsupportedProtocol(_) | Self::UnexpectedFrame(_)
        )
    }

    /// 落进会话错误。
    #[must_use]
    pub fn to_session_error(&self) -> SessionError {
        let message = match self {
            Self::RequestIdMismatch { expected, observed } => {
                format!("响应未回显 request_id：期望 {expected}，实际 {observed}")
            }
            Self::UnsupportedProtocol(declared) => {
                format!("桥声明协议版本 {declared}，本端只支持主版本 1")
            }
            Self::ContradictoryPartial => "success=false 同时携带 partial".to_string(),
            Self::Denied { code, message } => format!("{code}: {message}"),
            Self::EmptyResult => "桥成功应答但没有 result 载荷".to_string(),
            Self::UnexpectedFrame(label) => format!("等待响应时收到 {label} 帧"),
            Self::Transport(detail) => detail.clone(),
        };
        SessionError {
            code: self.code().to_string(),
            message,
            cancel_reason: None,
        }
    }
}

impl From<AttachFault> for JpaError {
    fn from(value: AttachFault) -> Self {
        match value {
            AttachFault::Denied { code, message } => classify_denial(&code, &message).into_error(),
            AttachFault::Transport(detail) => {
                JpaError::internal_failure(format!("attach 桥通信失败：{detail}"))
                    .with_module("jpa-collector-attach::attach")
            }
            other => JpaError::corrupted_data(other.to_session_error().message)
                .with_module("jpa-collector-attach::attach")
                .with_operation(other.code()),
        }
    }
}

// ───────────────────────────── 桥回的身份事实 ─────────────────────────────

/// `attach` 与 `get_info` 的返回（§5.5 的 Target Identity + §3.4 的分量交叉核对）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachInfo {
    /// 桥实际 attach 上的 PID（必须与会话绑定值相同，否则是 PID 切换）
    pub target_pid: u32,
    /// 目标 JVM 版本串（分量组第 5 项）
    pub jvm_version: String,
    /// 目标 JVM 启动时刻（毫秒，分量组第 2 项的桥侧观测）
    pub target_started_at_ms: i64,
    /// 桥宿主 JDK major（决定臂，§11.1）
    pub bridge_major: u32,
    /// 桥版本（进 `CollectionMetadata.bridge_version`）
    pub bridge_version: String,
    /// 协议版本（进 `CollectionMetadata.bridge_protocol_version`）
    pub protocol_version: String,
    /// 桥自己的 PID（与 target_pid 是两个进程，§4.2 的 Bridge ID）
    pub bridge_pid: Option<u32>,
    /// 桥宿主能否看到 `com.sun.tools.attach`。
    ///
    /// 三态而不是布尔：`Some(false)` 是「这台 JDK 真的没有 attach 能力」（JRE-only 安装），
    /// `None` 是「桥这一项没答」。`get_info` 会答、`attach` 不会答，两者本来就不是
    /// 同一件事——把 `None` 读成 `false` 就把「协议缺项」写成了「本机不支持」。
    pub attach_available: Option<bool>,
}

impl AttachInfo {
    /// 从 `result` 解析；缺字段即报错而**不填默认值**（同 `collector-jmx` 的口径）。
    pub fn parse(result: &jpa_collector_core::json::Value) -> Result<Self, JpaError> {
        let text = |key: &str| -> Result<String, JpaError> {
            result
                .get(key)
                .and_then(jpa_collector_core::json::Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| {
                    JpaError::corrupted_data(format!("attach 响应缺字段 {key}：不填默认值"))
                })
        };
        let number = |key: &str| -> Result<i64, JpaError> {
            result
                .get(key)
                .and_then(jpa_collector_core::json::Value::as_i64)
                .ok_or_else(|| {
                    JpaError::corrupted_data(format!("attach 响应缺字段 {key} 或不是整数"))
                })
        };
        Ok(Self {
            target_pid: u32::try_from(number("target_pid")?).map_err(|_| {
                JpaError::corrupted_data("attach 响应的 target_pid 超出 u32（负数或过大）")
            })?,
            jvm_version: text("jvm_version")?,
            target_started_at_ms: number("target_started_at_ms")?,
            bridge_major: u32::try_from(number("bridge_major")?)
                .map_err(|_| JpaError::corrupted_data("attach 响应的 bridge_major 超出 u32"))?,
            bridge_version: text("bridge_version")?,
            protocol_version: text("protocol_version")?,
            bridge_pid: result
                .get("bridge_pid")
                .and_then(jpa_collector_core::json::Value::as_i64)
                .and_then(|value| u32::try_from(value).ok()),
            attach_available: result
                .get("attach_available")
                .and_then(jpa_collector_core::json::Value::as_bool),
        })
    }

    /// 桥自身的身份（§4.2 的 `Bridge ID` 两字段）。
    ///
    /// `started_at_millis` 留 0：桥的启动时刻由 [`crate::attach`] 的进程监督层（复用
    /// `collector-core::bridge`）登记，桥回执里的 `bridge_started_at_ms` 是**宿主自报**，
    /// 不能未经交叉核对就写进身份。
    #[must_use]
    pub fn bridge_id(&self) -> BridgeId {
        BridgeId {
            pid: self.bridge_pid.unwrap_or(0),
            started_at_millis: 0,
        }
    }
}

/// `get_agent_properties` 的返回（§5.3 第 6 条）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentProperties {
    /// 属性表（键值原样保留，不筛不改名）
    pub entries: BTreeMap<String, String>,
}

/// 本地连接器地址所在的 agent 属性键（与 `JmxBridge.java` 同一字面量，用例核对）。
pub const LOCAL_CONNECTOR_ADDRESS_KEY: &str = "com.sun.management.jmxremote.localConnectorAddress";

impl AgentProperties {
    /// 从 `result` 解析（`properties` 为对象，值一律按字符串收）。
    pub fn parse(result: &jpa_collector_core::json::Value) -> Result<Self, JpaError> {
        let map = result
            .get("properties")
            .and_then(jpa_collector_core::json::Value::as_object)
            .ok_or_else(|| {
                JpaError::corrupted_data("get_agent_properties 响应缺 properties 对象")
            })?;
        let mut entries = BTreeMap::new();
        for (key, value) in map {
            let text = match value {
                jpa_collector_core::json::Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            entries.insert(key.clone(), text);
        }
        Ok(Self { entries })
    }

    /// 取一项。
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(String::as_str)
    }

    /// 本地连接器地址（没有 = 目标尚未起本地管理代理，是**事实**不是错误）。
    #[must_use]
    pub fn local_connector_address(&self) -> Option<&str> {
        self.get(LOCAL_CONNECTOR_ADDRESS_KEY)
    }

    /// 是否已具备 JMX 本地连接器。
    #[must_use]
    pub fn has_local_connector(&self) -> bool {
        self.local_connector_address().is_some()
    }
}

// ───────────────────────── Agent 加载（§6.3/§6.4/§6.7）─────────────────────────

/// `start_local_management_agent` 的返回。
///
/// 两个字段都是 `Option`：JDK 9+ 走 `startLocalManagementAgent()`、JDK 8 可能只走到
/// `loadAgent(management-agent.jar)`，而第三级降级后不保证能立即读到连接器地址。
/// 把「没读到」与「读到了但是空」合成一个非 Option 串，就会在报告里变成一条虚假的
/// 「本地连接器已就绪」。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StartLocalOutcome {
    /// 目标侧本地 JMX 连接器地址
    pub local_connector_address: Option<String>,
    /// 实际走通的降级层级名（`startLocalManagementAgent` /
    /// `getManagementAgent().startLocal()` / `loadAgent(management-agent.jar)`）
    pub method: Option<String>,
}

/// `list_jvms` 的单条候选（§5.3 第 1 条）。
///
/// `pid` 是**字符串**：attach descriptor 的 `id()` 不保证是纯数字（非 HotSpot provider
/// 可返带前缀的串），强行 `u32` 就会把一台真 JVM 默默丢掉。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JvmDescriptor {
    /// 描述符 id（通常就是 PID 的十进制串）
    pub pid: String,
    /// 主类/jar 名（未 attach 时可能是完整命令行）
    pub display_name: String,
    /// attach provider 名（两台 JDK 看不同时用它解释）
    pub provider_name: String,
}

/// 待加载的 Agent 工件（§6.4 九项验证结论的**载体**，不是验证器）。
///
/// 本模块不实现文件哈希与 manifest 校验：那是 `security`/`diagnostics` 的活，且
/// collector 层拿不到 `Approval`。这里做的是「上层说没验证，我就绝不发请求」这一道
/// 硬闸——§6.4 末句「不允许加载未经验证的任意 JAR」在 collector 侧的落点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentArtifact {
    /// 工件绝对路径（相对路径拒绝：它会在桥的 CWD 上解析出另一个文件）
    pub path: PathBuf,
    /// 已核对的 SHA-256（§6.4 第 5 项）
    pub sha256: Option<String>,
    /// 文件存在性已由上层核实（§6.4 第 1 项）
    pub exists: bool,
    /// manifest 完整（§6.4 第 3 项：`Agent-Class` 等四项）
    pub manifest_ok: bool,
    /// 版本兼容（§6.4 第 4 项）
    pub compatible: bool,
    /// 可信来源（§6.4 第 6 项：签名或白名单）
    pub trusted: bool,
    /// 授权位（§6.3 第 2 步 + §8.3「主动诊断必须进行显式授权」；D-155）
    pub approved: bool,
    /// Agent 版本（§6.6 第 1 项）
    pub agent_version: Option<String>,
    /// 配置版本（§6.6 第 2 项，§6.7 第 5 项的幂等判据）
    pub config_version: Option<String>,
    /// 结构化参数（§6.6「不得简单地将任意用户输入拼接为命令或执行代码」）
    pub options: BTreeMap<String, String>,
}

impl AgentArtifact {
    /// 一个明显未经验证的占位构造（各验证位全 `false`）。
    ///
    /// 故意不提供「默认已验证」的构造器：那会让「忘了填」变成静默放行。
    #[must_use]
    pub fn unverified(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            sha256: None,
            exists: false,
            manifest_ok: false,
            compatible: false,
            trusted: false,
            approved: false,
            agent_version: None,
            config_version: None,
            options: BTreeMap::new(),
        }
    }

    /// 逐条列出缺哪一项：§6.4 的六条工件侧事实（路径/存在/Manifest/兼容/可信/SHA-256）
    /// + §6.3 第 2 步的授权位 + §6.6 的两个版本字段，共九处。
    ///
    /// §6.4 的第 7、8、9 项（权限范围 / 资源预算 / 允许的操作类型）是**会话级**策略，
    /// 由 `budget` 与上层授权判，不属工件自身，故不在本表（D-155）。
    ///
    /// 返回的是「缺口清单」而不是 bool：§6.4 要求「验证失败时提供明确的失败原因」，
    /// 只说「不行」会让调用方只能猜哪一项没做。
    #[must_use]
    pub fn verification_gaps(&self) -> Vec<&'static str> {
        let mut gaps = Vec::new();
        if !self.path.is_absolute() {
            gaps.push("路径不是绝对路径（相对路径会在桥的工作目录上解析成另一个文件）");
        }
        if !self.exists {
            gaps.push("文件存在性未核实（§6.4 第 1 项）");
        }
        if !self.manifest_ok {
            gaps.push("Manifest 完整性未核实（§6.4 第 3 项）");
        }
        if !self.compatible {
            gaps.push("版本兼容性未核实（§6.4 第 4 项）");
        }
        if !self.trusted {
            gaps.push("签名或可信来源未核实（§6.4 第 6 项）");
        }
        if self.sha256.is_none() {
            gaps.push("缺少 SHA-256 完整性校验值（§6.4 第 5 项）");
        }
        if !self.approved {
            gaps.push("缺少显式授权（§6.3 第 2 步 + §8.3）");
        }
        if self.agent_version.is_none() {
            gaps.push("缺少 Agent Version（§6.6 第 1 项）");
        }
        if self.config_version.is_none() {
            gaps.push("缺少 Configuration Version（§6.6 第 2 项，重复加载防护的判据）");
        }
        gaps
    }

    /// 是否可加载。
    #[must_use]
    pub fn is_loadable(&self) -> bool {
        self.verification_gaps().is_empty()
    }

    /// 拼 `loadAgent` 的 agentArgs：**结构化键值序列**，绝不拼用户自由文本。
    ///
    /// §6.6 末句禁止「将任意用户输入拼接为命令或执行代码」。本函数只吃
    /// [`AgentArtifact::options`] 的键值，并对键名做字符白名单（含 `=`/`;` 的键会
    /// 改变参数结构，等于让调用方注入额外字段）。
    pub fn render_options(&self) -> Result<String, JpaError> {
        let mut parts = Vec::with_capacity(self.options.len() + 2);
        if let Some(version) = &self.agent_version {
            parts.push(format!("agentVersion={version}"));
        }
        if let Some(config) = &self.config_version {
            parts.push(format!("configVersion={config}"));
        }
        for (key, value) in &self.options {
            if !is_option_key_safe(key) {
                return Err(JpaError::invalid_input(format!(
                    "Agent 参数键 {key} 含分隔符或非白名单字符：§6.6 禁止把用户输入拼成命令"
                ))
                .with_module("jpa-collector-attach::attach")
                .with_operation("render_options"));
            }
            parts.push(format!("{key}={value}"));
        }
        Ok(parts.join(";"))
    }
}

/// 参数键白名单：ASCII 字母数字 + `_` + `-` + `.`，且不得为空。
#[must_use]
fn is_option_key_safe(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
}

// ───────────────────────── 操作台账（§4.4 第 4 条）─────────────────────────

/// 单次操作的起止时间与结论。
#[derive(Debug, Clone, PartialEq)]
pub struct OperationRecord {
    /// 操作名
    pub operation: String,
    /// 请求身份
    pub request_id: String,
    /// 开始时间
    pub started_at: Timestamp,
    /// 结束时间（未结束为 `None`）
    pub ended_at: Option<Timestamp>,
    /// 结论标签
    pub outcome: OperationOutcome,
}

/// 操作结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationOutcome {
    /// 进行中
    InFlight,
    /// 成功
    Succeeded,
    /// 失败
    Failed,
    /// 被本地策略拒绝（没发请求）
    RefusedLocally,
}

impl OperationOutcome {
    /// 规范标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::InFlight => "IN_FLIGHT",
            Self::Succeeded => "SUCCEEDED",
            Self::Failed => "FAILED",
            Self::RefusedLocally => "REFUSED_LOCALLY",
        }
    }
}

// ───────────────────────────── 编排主体 ─────────────────────────────

/// Attach 桥编排器（一个桥宿主进程对应一个实例，§4.4 第 1 条）。
pub struct AttachBridge<T: AttachTransport> {
    transport: T,
    timeouts: AttachTimeouts,
    session: Option<CollectionSession>,
    /// 是否已 attach 上（决定 detach 该不该发）
    attached: bool,
    /// 本会话是否在目标 JVM 里启动过本地管理代理（§4.4 影响记录）
    agent_started: bool,
    /// detach 的结论（`None` = 尚未尝试；与「成功」不同义）
    detach_record: Option<DetachRecord>,
    ledger: Vec<OperationRecord>,
}

/// detach 的结论（§4.4 第 6 条要求「失败必须记录」，故它是**值**而不是 `Result`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetachRecord {
    /// 已成功 detach
    Detached {
        /// 完成时刻
        at: Timestamp,
    },
    /// detach 失败，带原因
    Failed {
        /// 完成时刻
        at: Timestamp,
        /// 错误（§4.4 第 6 条：不得伪装成成功）
        error: SessionError,
    },
    /// 从未 attach，无东西可 detach（**不是失败**，但也不能记成已回收）
    NotAttached,
}

impl DetachRecord {
    /// 是否算回收完成。
    #[must_use]
    pub const fn is_done(&self) -> bool {
        matches!(self, Self::Detached { .. } | Self::NotAttached)
    }
}

impl<T: AttachTransport> AttachBridge<T> {
    /// 组装一个桥句柄（超时配置校验在 [`Self::validate_timeouts`]）。
    #[must_use]
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            timeouts: AttachTimeouts::defaults(),
            session: None,
            attached: false,
            agent_started: false,
            detach_record: None,
            ledger: Vec::new(),
        }
    }

    /// 设置超时（构造后设置，避免 `new` 的六参数签名）。
    #[must_use]
    pub fn with_timeouts(mut self, timeouts: AttachTimeouts) -> Self {
        self.timeouts = timeouts;
        self
    }

    /// 校验超时配置。
    pub fn validate_timeouts(&self) -> Result<(), JpaError> {
        self.timeouts.validate()
    }

    /// 当前会话（未 begin 为 `None`）。
    #[must_use]
    pub fn session(&self) -> Option<&CollectionSession> {
        self.session.as_ref()
    }

    /// 当前会话状态（未 begin 为 `Created` 语义的 `None`）。
    #[must_use]
    pub fn state(&self) -> Option<SessionState> {
        self.session.as_ref().map(|session| session.state)
    }

    /// 是否已 attach（决定 `Drop` 侧要不要补发 detach）。
    #[must_use]
    pub const fn is_attached(&self) -> bool {
        self.attached
    }

    /// 本会话是否在目标里启动过本地管理代理（对目标的**可见影响**，必须上报上层落
    /// `TargetImpact`；不做影响记录的「低风险操作」是话术不是事实）。
    #[must_use]
    pub const fn started_agent(&self) -> bool {
        self.agent_started
    }

    /// detach 结论（未尝试为 `None`）。
    #[must_use]
    pub fn detach_record(&self) -> Option<&DetachRecord> {
        self.detach_record.as_ref()
    }

    /// 操作台账（§4.4 第 4 条的可见面）。
    #[must_use]
    pub fn ledger(&self) -> &[OperationRecord] {
        &self.ledger
    }

    /// 台账里是否还有未收尾的操作（有 = 违反 §4.4 第 4 条，用例反证入口）。
    #[must_use]
    pub fn unfinished_operations(&self) -> Vec<&OperationRecord> {
        self.ledger
            .iter()
            .filter(|record| record.ended_at.is_none())
            .collect()
    }

    /// 绑定一个会话（§4.4 第 1 条：一个会话只绑一个 JVM 实例）。
    ///
    /// 已有活动（非终态）会话时**拒绝**再开一个：静默替换会话正是 §4.4 第 2 条禁止的
    /// 「在会话中静默切换目标 PID」的 Rust 侧对应物。
    pub fn begin(&mut self, session: CollectionSession) -> Result<(), JpaError> {
        if let Some(current) = &self.session {
            if !current.state.is_terminal() {
                return Err(JpaError::invalid_input(format!(
                    "本桥已绑定会话 {}（状态 {}），不得静默替换目标 pid={}",
                    current.session_id,
                    current.state.label(),
                    session.process_id
                ))
                .with_module("jpa-collector-attach::attach")
                .with_operation("begin"));
            }
        }
        if session.process_id == 0 {
            return Err(JpaError::invalid_input(
                "会话的 process_id 为 0：没有寻址值的会话不可能前进",
            )
            .with_module("jpa-collector-attach::attach")
            .with_operation("begin"));
        }
        if session.state != SessionState::Created {
            return Err(JpaError::invalid_input(format!(
                "会话必须从 CREATED 起（当前 {}）：状态机唯一住在 collector-core::lifecycle",
                session.state.label()
            ))
            .with_module("jpa-collector-attach::attach")
            .with_operation("begin"));
        }
        self.attached = false;
        self.agent_started = false;
        self.detach_record = None;
        self.ledger.clear();
        self.session = Some(session);
        Ok(())
    }

    /// 执行 §3.5 六条确认并推进 `Created → Validating`。
    ///
    /// 确认结论不是 `Confirmed` 时会话落 `Rejected` 并带原因——**不发任何 attach 请求**。
    /// 这一步是 §5.5 末句「PID 必须经过二次身份验证，不能直接信任请求中的 PID」的落点：
    /// 调用方只能把已校验的 PID 交进来，而校验结论由 [`crate::identity::confirm_target`] 产出。
    pub fn validate_target(
        &mut self,
        confirmation: &TargetConfirmation,
        now: Timestamp,
    ) -> Result<(), JpaError> {
        let session = self.active_session("validate_target")?;
        lifecycle::advance(session, SessionState::Validating, now.clone())?;
        match &confirmation.verdict {
            ConfirmationVerdict::Confirmed => Ok(()),
            ConfirmationVerdict::Rejected(reason) => {
                let error = SessionError {
                    code: "TARGET_CONFIRMATION_REJECTED".to_string(),
                    message: reason.clone(),
                    cancel_reason: None,
                };
                lifecycle::terminate(session, SessionState::Rejected, Some(error), now)
            }
            ConfirmationVerdict::NeedsUserReselect(reason) => {
                // §3.5 末句要的是「要求用户重新选择目标」，不是自动继续：落 Rejected
                // 并把「需要重选」写进 code，让 CLI 能给出一条可行动的提示。
                let error = SessionError {
                    code: "NEEDS_USER_RESELECT".to_string(),
                    message: reason.clone(),
                    cancel_reason: None,
                };
                lifecycle::terminate(session, SessionState::Rejected, Some(error), now)
            }
        }
    }

    /// 发 `attach` 帧：`Validating → Attaching → ATTACHED`。
    ///
    /// 桥回执的 `target_pid` 与会话绑定的 PID 不一致时**判失败而不是改会话**
    /// （§4.4 第 2 条）。落态取 `TargetExited`：PID 变了说明原进程已不在，
    /// 继续下去采到的是另一个 JVM。
    pub fn attach(&mut self, request_id: &str, now: Timestamp) -> Result<AttachInfo, JpaError> {
        self.attach_with_evidence(request_id, now, None)
    }

    /// 同上，但带上 `ps` 拿到的非 attach 旁证（⇒ D-163）。
    ///
    /// 为什么旁证由调用方交进来而不是在这里自己跑 `ps`：本类型只握有
    /// [`AttachTransport`]（与桥的管道），而 `ps` 属于**发现层**的通道（见
    /// [`crate::discovery`]）；在 attach 里新开一个命令执行面会把「一个实例一个桥」
    /// 的约（§4.4 第 1 条）撑破。调用方在 §3.5 的目标确认那一步本来就已经采过
    /// `process_alive`，递过来是零额外成本。
    pub fn attach_with_evidence(
        &mut self,
        request_id: &str,
        now: Timestamp,
        evidence: Option<DenialEvidence>,
    ) -> Result<AttachInfo, JpaError> {
        let session = self.active_session("attach")?;
        if session.state != SessionState::Validating {
            return Err(JpaError::invalid_input(format!(
                "attach 前必须先完成目标确认（当前状态 {}）",
                session.state.label()
            ))
            .with_module("jpa-collector-attach::attach")
            .with_operation("attach"));
        }
        lifecycle::advance(session, SessionState::Attaching, now.clone())?;
        let call = self.call(request_id, operation::ATTACH, request_id, now.clone())?;
        match call {
            Ok(result) => {
                let info = AttachInfo::parse(&result)?;
                let bound = self
                    .session
                    .as_ref()
                    .map_or(0, |session| session.process_id);
                if info.target_pid != bound {
                    let session = self.active_session("attach")?;
                    let error = SessionError {
                        code: "TARGET_IDENTITY_MISMATCH".to_string(),
                        message: format!(
                            "会话绑定 pid={bound}，桥回执 target_pid={}：按目标已变更处理，不得静默切换",
                            info.target_pid
                        ),
                        cancel_reason: None,
                    };
                    let _ = lifecycle::terminate(
                        session,
                        SessionState::TargetExited,
                        Some(error),
                        now.clone(),
                    );
                    return Err(JpaError::corrupted_data(
                        "attach 回执的 target_pid 与会话绑定值不符（§4.4 第 2 条）",
                    )
                    .with_module("jpa-collector-attach::attach")
                    .with_operation("attach"));
                }
                // 先推状态再置位：`attached` 为真就必须意味着会话已在 ATTACHED，
                // 否则一次非法转移会把「已 attach」这个假事实留在对象里。
                let session = self.active_session("attach")?;
                lifecycle::advance(session, SessionState::Attached, now)?;
                self.attached = true;
                Ok(info)
            }
            Err(fault) => {
                let session = self.active_session("attach")?;
                // 先算一次归因：会话落态与返回给上层的 JpaError **必须同源**。
                // 各算一次的话，旁证把结论从 DisabledByTarget 改成 NotAttachable 时，
                // 状态对了而错误仍是 `PermissionDenied`（退出码与可行动建议跟着错）。
                let denial = match &fault {
                    AttachFault::Denied { code, message } => {
                        Some(classify_denial_with(code, message, evidence))
                    }
                    _ => None,
                };
                // 非 Denied 的失败（管道断、帧不对）一律落 Failed：那是我方或桥的故障。
                let to = denial
                    .as_ref()
                    .map_or(SessionState::Failed, |denial| denial.session_state());
                let _ = lifecycle::terminate(session, to, Some(fault.to_session_error()), now);
                Err(match denial {
                    Some(denial) => denial.into_error(),
                    None => fault.into(),
                })
            }
        }
    }

    /// 读目标 agent 属性（§5.3 第 6 条）。只读，不改目标状态。
    pub fn agent_properties(
        &mut self,
        request_id: &str,
        now: Timestamp,
    ) -> Result<AgentProperties, JpaError> {
        self.require_attached("get_agent_properties")?;
        let call = self.call(request_id, operation::GET_AGENT_PROPERTIES, request_id, now)?;
        match call {
            Ok(result) => AgentProperties::parse(&result),
            Err(fault) => Err(Self::note_operation_failure(fault)),
        }
    }

    /// 启动目标侧本地管理代理（§5.3 第 2 条的派生能力，JMX 本地连接器的前置）。
    ///
    /// 这是**有副作用**的操作：在目标 JVM 里多起一个本地服务，因此 [`Self::started_agent`]
    /// 必须为真并进影响记录（不做影响记录的「低风险操作」是话术不是事实）。
    /// 降级到的**方法名也一并返回**：POC-13 要能说清「这台 JDK 是怎么起起来的」，
    /// 否则 §16.4 的 7 态标签在 JDK 8 臂上就是凭猜。
    pub fn start_local_management_agent(
        &mut self,
        request_id: &str,
        now: Timestamp,
    ) -> Result<StartLocalOutcome, JpaError> {
        self.require_attached(operation::START_LOCAL_MANAGEMENT_AGENT)?;
        let call = self.call(
            request_id,
            operation::START_LOCAL_MANAGEMENT_AGENT,
            request_id,
            now,
        )?;
        match call {
            Ok(result) => {
                self.agent_started = true;
                let text = |key: &str| {
                    result
                        .get(key)
                        .and_then(jpa_collector_core::json::Value::as_str)
                        .map(str::to_string)
                };
                Ok(StartLocalOutcome {
                    local_connector_address: text("local_connector_address"),
                    method: text("method"),
                })
            }
            Err(fault) => Err(Self::note_operation_failure(fault)),
        }
    }

    /// 存活探测（§4.1 连接流程的第一跳）。
    ///
    /// `attach_available` 是**桥宿主**能不能看到 `com.sun.tools.attach`：它在 attach 之前
    /// 就能知道，且它是「这台 JDK 不支持」与「目标拒绝 attach」分家的第一条证据。
    pub fn ping(&mut self, request_id: &str, now: Timestamp) -> Result<bool, JpaError> {
        self.require_live(operation::PING)?;
        let call = self.call(request_id, operation::PING, request_id, now)?;
        match call {
            Ok(result) => Ok(result
                .get("alive")
                .and_then(jpa_collector_core::json::Value::as_bool)
                .unwrap_or(false)),
            Err(fault) => Err(Self::note_operation_failure(fault)),
        }
    }

    /// 桥宿主与目标的可得事实（§5.5 第 2 项）。attach **之前**也可调。
    ///
    /// `attach_available` 就在返回里（[`AttachInfo::attach_available`]）：它在 attach 之前
    /// 就能知道，且它是「这台 JDK 不支持」与「目标拒绝 attach」分家的第一条证据。
    pub fn info(&mut self, request_id: &str, now: Timestamp) -> Result<AttachInfo, JpaError> {
        self.require_live(operation::GET_INFO)?;
        let call = self.call(request_id, operation::GET_INFO, request_id, now)?;
        match call {
            Ok(result) => AttachInfo::parse(&result),
            Err(fault) => Err(Self::note_operation_failure(fault)),
        }
    }

    /// `VirtualMachine.list()` 的候选（§5.3 第 1 条）。
    ///
    /// 与 [`crate::discovery`] 的 `ps` / `jcmd -l` / `/proc` 臂互为**交叉核对**：
    /// POC-02 实测 `jcmd -l` 看不到禁用 attach 的实例，而那正是最需要被诊断的一类。
    pub fn list_jvms(
        &mut self,
        request_id: &str,
        now: Timestamp,
    ) -> Result<Vec<JvmDescriptor>, JpaError> {
        self.require_live(operation::LIST_JVMS)?;
        let call = self.call(request_id, operation::LIST_JVMS, request_id, now)?;
        match call {
            Ok(result) => {
                let rows = result
                    .get("jvms")
                    .and_then(jpa_collector_core::json::Value::as_array);
                let Some(rows) = rows else {
                    return Err(
                        JpaError::corrupted_data("list_jvms 响应缺 jvms 数组：不填默认值")
                            .with_module("jpa-collector-attach::attach")
                            .with_operation(operation::LIST_JVMS),
                    );
                };
                let mut descriptors = Vec::with_capacity(rows.len());
                for row in rows {
                    // pid 是一行存在的唯一理由：缺了它这条候选没法跟 ps / jcmd -l / /proc 对账，
                    // 补成空串会让「目标不在列表里」这个结论不再可信（§5.5 的二次校验同理）。
                    // display_name / provider_name 则确实可空——`jps` 对无主类进程就报空，
                    // 默认 provider 的名字也是空串，那两类是**证据缺失**而非**协议违规**。
                    let pid = match row.get("pid") {
                        Some(jpa_collector_core::json::Value::String(text)) => text.clone(),
                        // 数字型 pid 按字面收下：`VirtualMachineDescriptor::id()` 是字符串，
                        // 但桥的序列化写法可能变，这里不该因为引号消失就丢掉一台 JVM。
                        Some(other) => other.to_string(),
                        None => {
                            return Err(JpaError::corrupted_data(
                                "list_jvms 有一行缺 pid：宁可整条失败，也不留一个空 PID 的候选",
                            )
                            .with_module("jpa-collector-attach::attach")
                            .with_operation(operation::LIST_JVMS));
                        }
                    };
                    let field = |key: &str| {
                        row.get(key).map_or_else(String::new, |value| match value {
                            jpa_collector_core::json::Value::String(text) => text.clone(),
                            other => other.to_string(),
                        })
                    };
                    descriptors.push(JvmDescriptor {
                        pid,
                        display_name: field("display_name"),
                        provider_name: field("provider_name"),
                    });
                }
                Ok(descriptors)
            }
            Err(fault) => Err(Self::note_operation_failure(fault)),
        }
    }

    /// 目标系统属性（§5.3 第 5 条）。只读，但**必须先 attach**（§4.1 连接流程）。
    pub fn system_properties(
        &mut self,
        request_id: &str,
        now: Timestamp,
    ) -> Result<AgentProperties, JpaError> {
        self.require_attached(operation::GET_SYSTEM_PROPERTIES)?;
        let call = self.call(
            request_id,
            operation::GET_SYSTEM_PROPERTIES,
            request_id,
            now,
        )?;
        match call {
            Ok(result) => AgentProperties::parse(&result),
            Err(fault) => Err(Self::note_operation_failure(fault)),
        }
    }

    /// 让桥自己退出（§4.4 第 3 条「attach 完成后尽快 detach」之后的收尾）。
    ///
    /// 发不出也不报错：本端紧接着就要 `kill + wait`，把「桥已退」再报一次失败
    /// 会让调用方以为回收没做成。
    pub fn shutdown(&mut self, request_id: &str, now: Timestamp) {
        let _ = self.call(request_id, operation::SHUTDOWN, request_id, now);
    }

    /// 加载 Agent（§5.3 第 4 条 + §6.3 流程 + §6.4 前置）。
    ///
    /// **未通过 §6.4 验证的工件根本不发请求**（§6.4 末句 + §8.5「任意 Agent 加载」禁止）。
    /// 缺口列表原样进错误消息，让调用方知道差哪几项而不是「就是不给」。
    pub fn load_agent(
        &mut self,
        request_id: &str,
        artifact: &AgentArtifact,
        now: Timestamp,
    ) -> Result<(), JpaError> {
        self.require_attached(operation::LOAD_AGENT)?;
        let gaps = artifact.verification_gaps();
        if !gaps.is_empty() {
            self.note_refused_locally(operation::LOAD_AGENT, request_id, now.clone());
            return Err(JpaError::permission_denied(format!(
                "Agent 工件未通过 §6.4 验证，拒绝加载：{}",
                gaps.join("；")
            ))
            .with_module("jpa-collector-attach::attach")
            .with_operation(operation::LOAD_AGENT));
        }
        let options = artifact.render_options()?;
        let payload = jpa_collector_core::json::json!({
            "agent_path": artifact.path.display().to_string(),
            "agent_args": options,
            "sha256": artifact.sha256.clone(),
            "config_version": artifact.config_version.clone(),
        });
        let call =
            self.call_with_payload(request_id, operation::LOAD_AGENT, request_id, payload, now)?;
        match call {
            Ok(_) => Ok(()),
            Err(fault) => Err(Self::note_operation_failure(fault)),
        }
    }

    /// 发 `detach` 帧（§4.4 第 3 条「Attach 完成后应尽快 Detach」）。
    ///
    /// 失败路径落 `DetachFailed` 且**必须带 error**（§4.4 第 6 条）。这里刻意不把
    /// 传输失败当成 detach 失败之外的另一件事：桥都联系不上时，detach 事实上就是
    /// 没做成，记成 `Completed` 会让「目标里残留一个 attach 会话」变成隐形事实。
    ///
    /// 未 attach 过**不推状态**：转移表里没有 `Validating → Detaching` 这条边，硬推会
    /// 在清理路径上报一个与本条纪律无关的非法转移错，把真正的 detach 事实盖掉。
    pub fn detach(&mut self, request_id: &str, now: Timestamp) -> Result<(), JpaError> {
        let _ = self.active_session("detach")?;
        if !self.attached {
            // 结论只记第一次：回收已完成后再补一句 NotAttached，会把「我们真的 detach 过」
            // 这个事实抹掉（§6.7 幂等）。
            if self.detach_record.is_none() {
                self.detach_record = Some(DetachRecord::NotAttached);
            }
            return Ok(());
        }
        let session = self.active_session("detach")?;
        lifecycle::advance(session, SessionState::Detaching, now.clone())?;
        match self.call(request_id, operation::DETACH, request_id, now.clone())? {
            Ok(_) => {
                self.attached = false;
                self.detach_record = Some(DetachRecord::Detached { at: now });
                Ok(())
            }
            Err(fault) => {
                let session_error = fault.to_session_error();
                self.detach_record = Some(DetachRecord::Failed {
                    at: now.clone(),
                    error: session_error.clone(),
                });
                self.attached = false;
                let session = self.active_session("detach")?;
                lifecycle::detach_failed(session, session_error, now.clone())?;
                // 状态已落 DetachFailed，但调用方必须能直接看到失败：只靠
                // `detach_record()` 返翻错误就是把§4.4 第 6 条交给调用方自觉。
                Err(fault.into())
            }
        }
    }

    /// detach 成功后收尾（必须带结果，否则 `is_well_formed` 判违规）。
    pub fn complete(&mut self, result: CollectionResult, now: Timestamp) -> Result<(), JpaError> {
        let session = self.active_session("complete")?;
        lifecycle::complete(session, result, now)
    }

    /// 异常收尾（失败 / 超时 / 目标退出 / 被拒）。
    pub fn terminate(
        &mut self,
        to: SessionState,
        error: Option<SessionError>,
        now: Timestamp,
    ) -> Result<(), JpaError> {
        let session = self.active_session("terminate")?;
        lifecycle::terminate(session, to, error, now)
    }

    /// 只访问状态机谓词（供上层做展示与断言）。
    #[must_use]
    pub fn can_go(to: SessionState, next: SessionState) -> bool {
        lifecycle::allowed(to, next)
    }

    // ───────────────────────── 内部 ─────────────────────────

    fn active_session(&mut self, at: &str) -> Result<&mut CollectionSession, JpaError> {
        if self.session.is_none() {
            return Err(JpaError::invalid_input(format!(
                "{at} 之前必须先 begin 一个会话（§4.2 的十字段不得凭空补）"
            ))
            .with_module("jpa-collector-attach::attach")
            .with_operation(at));
        }
        Ok(self.session.as_mut().expect("上一行刚判过 Some"))
    }

    fn require_attached(&mut self, at: &str) -> Result<(), JpaError> {
        let session = self.active_session(at)?;
        if session.state != SessionState::Attached && session.state != SessionState::Executing {
            return Err(JpaError::invalid_input(format!(
                "{at} 只能在 ATTACHED/EXECUTING 下执行（当前 {}）",
                session.state.label()
            ))
            .with_module("jpa-collector-attach::attach")
            .with_operation(at));
        }
        if !is_allowed(at) {
            return Err(JpaError::permission_denied(format!(
                "{at} 不在操作白名单内，拒绝发出（JPA-03-004 §8.4 未知操作默认拒绝）"
            ))
            .with_exit_code(jpa_kernel::ExitCode::PolicyDenied)
            .with_module("jpa-collector-attach::attach")
            .with_operation(at));
        }
        if session.state == SessionState::Attached {
            lifecycle::advance(session, SessionState::Executing, Timestamp::now())?;
        }
        Ok(())
    }

    /// attach **之前**就能调的操作的门禁（§4.1 连接流程的前两跳）。
    ///
    /// 不要求会话已进入 `Attached`，但仍然要求：操要在白名单内、会话存在且未终态。
    /// 「终态会话不得再发帧」不是过度保守：一个已落 `TargetExited` 的会话继续发
    /// `list_jvms`，产的是一个 unrelated JVM 的事实却被记在原会话名下。
    fn require_live(&mut self, at: &str) -> Result<(), JpaError> {
        let session = self.active_session(at)?;
        if session.state.is_terminal() {
            return Err(JpaError::invalid_input(format!(
                "{at} 不能跑在已终态的会话上（当前 {}）",
                session.state.label()
            ))
            .with_module("jpa-collector-attach::attach")
            .with_operation(at));
        }
        if !is_allowed(at) {
            return Err(JpaError::permission_denied(format!(
                "{at} 不在操作白名单内，拒绝发出（JPA-03-004 §8.4 未知操作默认拒绝）"
            ))
            .with_exit_code(jpa_kernel::ExitCode::PolicyDenied)
            .with_module("jpa-collector-attach::attach")
            .with_operation(at));
        }
        Ok(())
    }

    fn call(
        &mut self,
        request_id: &str,
        operation: &str,
        ledger_key: &str,
        now: Timestamp,
    ) -> Result<Result<jpa_collector_core::json::Value, AttachFault>, JpaError> {
        self.call_with_payload(
            request_id,
            operation,
            ledger_key,
            jpa_collector_core::json::json!({}),
            now,
        )
    }

    fn call_with_payload(
        &mut self,
        request_id: &str,
        operation: &str,
        ledger_key: &str,
        payload: jpa_collector_core::json::Value,
        now: Timestamp,
    ) -> Result<Result<jpa_collector_core::json::Value, AttachFault>, JpaError> {
        if !is_allowed(operation) {
            self.note_refused_locally(ledger_key, request_id, now);
            return Ok(Err(AttachFault::Denied {
                code: "UNKNOWN_OPERATION".to_string(),
                message: format!("{operation} 不在 §8.4 白名单内，本端已拒"),
            }));
        }
        let mut request = protocol::request(request_id, operation, payload);
        let (pid, identity) = self.session.as_ref().map_or((0, None), |session| {
            (session.process_id, session.jvm_instance_id)
        });
        request.target = Some(protocol::BridgeTarget {
            pid,
            jvm_instance_id: identity.map(|value| value.to_string()),
            // §5.5 末句：能走到这里说明 validate_target 已把确认结论吃下
            identity_verified: true,
        });
        request.options.timeout_ms = Some(AttachTimeouts::millis(self.timeouts.operation));
        let index = self.ledger.len();
        self.ledger.push(OperationRecord {
            operation: ledger_key.to_string(),
            request_id: request_id.to_string(),
            started_at: now.clone(),
            ended_at: None,
            outcome: OperationOutcome::InFlight,
        });
        let response = self.transport.exchange(&request);
        let settled = match response {
            Ok(response) => Self::gate(&request, &response),
            Err(error) => Err(AttachFault::Transport(error.to_string())),
        };
        self.ledger[index].ended_at = Some(Timestamp::now());
        self.ledger[index].outcome = match &settled {
            Ok(_) => OperationOutcome::Succeeded,
            Err(_) => OperationOutcome::Failed,
        };
        Ok(settled)
    }

    /// 按响应契约校验一个响应行（§5.5 九项的判定）。
    pub fn gate(
        request: &BridgeRequest,
        response: &BridgeResponse,
    ) -> Result<jpa_collector_core::json::Value, AttachFault> {
        if response.request_id != request.request_id {
            return Err(AttachFault::RequestIdMismatch {
                expected: request.request_id.clone(),
                observed: response.request_id.clone(),
            });
        }
        if !protocol::major_supported(&response.protocol_version) {
            return Err(AttachFault::UnsupportedProtocol(
                response.protocol_version.clone(),
            ));
        }
        if response.is_contradictory() {
            return Err(AttachFault::ContradictoryPartial);
        }
        if !response.success {
            return Err(AttachFault::Denied {
                code: response
                    .error_code
                    .clone()
                    .unwrap_or_else(|| "UNSPECIFIED".to_string()),
                message: response
                    .error_message
                    .clone()
                    .unwrap_or_else(|| "桥未给出消息".to_string()),
            });
        }
        response.result.clone().ok_or(AttachFault::EmptyResult)
    }

    /// 把一次门禁失败转成统一错误（不推状态：状态推进由调用方按语义决定）。
    fn note_operation_failure(fault: AttachFault) -> JpaError {
        fault.into()
    }

    fn note_refused_locally(&mut self, operation: &str, request_id: &str, now: Timestamp) {
        self.ledger.push(OperationRecord {
            operation: operation.to_string(),
            request_id: request_id.to_string(),
            started_at: now.clone(),
            ended_at: Some(now),
            outcome: OperationOutcome::RefusedLocally,
        });
    }
}

/// 用于时间戳的 `Duration` 别名再导出（避免调用方再引一次 kernel）。
pub type AttachDuration = Duration;

#[cfg(test)]
mod tests {
    use jpa_collector_core::contract::{AdapterId, CollectionMetadata};
    use jpa_collector_core::json::{json, Value};
    use jpa_domain::ids::CollectionSessionId;
    use jpa_kernel::SourceKind;

    use super::*;

    /// 用例里那个 agent JAR 的落点：**必须是本机视角下的绝对路径**。
    ///
    /// `verification_gaps()` 的第一项直接走 `Path::is_absolute()`，而 Windows 上
    /// `"/opt/jpa/agent.jar"` 缺盘符、只算「当前盘根下的相对路径」——九项前置就会
    /// 平白多出一条「路径不是绝对路径」缺口，`is_loadable()` 也永远为假。
    /// 判据本身没错（§6.4 第 2 项），错的是夹具的平台假设（同族见 D-344）。
    /// 两臂都取「带子目录的三段路径」，段数与叶子名一致，不给任一臂额外便利。
    #[cfg(unix)]
    const AGENT_JAR: &str = "/opt/jpa/agent.jar";
    #[cfg(not(unix))]
    const AGENT_JAR: &str = "C:/opt/jpa/agent.jar";

    /// 脚本化的应答（按 operation 匹配）。
    enum Answer {
        /// 成功并回一个 result
        Ok(Value),
        /// 正常应答但拒绝（带码与原文消息）
        Denied(&'static str, &'static str),
        /// 传输层失败（管道断 / 桥崩）
        Transport,
    }

    /// 假桥：记录实际发出过的操作，未脚本化的操作一律报「没写到脚本」。
    ///
    /// 默认值是失败而不是成功：把「没脚本」读成成功，用例会在覆盖漏缺时变绿。
    #[derive(Default)]
    struct FakeTransport {
        answers: BTreeMap<String, Answer>,
        seen: Vec<String>,
    }

    impl FakeTransport {
        fn new() -> Self {
            Self::default()
        }

        fn ok(&mut self, operation: &str, result: Value) -> &mut Self {
            self.answers
                .insert(operation.to_string(), Answer::Ok(result));
            self
        }

        fn denied(&mut self, operation: &str, code: &'static str, msg: &'static str) -> &mut Self {
            self.answers
                .insert(operation.to_string(), Answer::Denied(code, msg));
            self
        }

        fn transport_down(&mut self, operation: &str) -> &mut Self {
            self.answers
                .insert(operation.to_string(), Answer::Transport);
            self
        }

        fn seen(&self) -> &[String] {
            &self.seen
        }
    }

    impl AttachTransport for FakeTransport {
        fn exchange(&mut self, request: &BridgeRequest) -> Result<BridgeResponse, JpaError> {
            self.seen.push(request.operation.clone());
            match self.answers.get(&request.operation) {
                Some(Answer::Ok(result)) => Ok(protocol::ok_response(request, result.clone())),
                Some(Answer::Denied(code, message)) => {
                    Ok(protocol::error_response(request, *code, *message))
                }
                Some(Answer::Transport) => {
                    Err(JpaError::internal_failure("管道断：假传输层模拟桥崩溃"))
                }
                None => Err(JpaError::internal_failure(format!(
                    "no script for operation {}",
                    request.operation
                ))),
            }
        }
    }

    /// 与 Java `identity()` 拼法一致的 attach/get_info 回执。
    fn identity_of(pid: i64) -> Value {
        json!({
            "target_pid": pid,
            "jvm_version": "21.0.5",
            "target_started_at_ms": 1_700_000_000_000i64,
            "bridge_major": 21,
            "bridge_version": "0.5.0",
            "protocol_version": "1.0",
            "bridge_pid": 4242
        })
    }

    fn session_for(pid: u32) -> CollectionSession {
        CollectionSession::new(
            CollectionSessionId::new(),
            pid,
            BridgeId::UNBOUND,
            operation::ATTACH,
        )
    }

    fn confirmed() -> TargetConfirmation {
        TargetConfirmation {
            checks: Vec::new(),
            verdict: ConfirmationVerdict::Confirmed,
        }
    }

    /// 已绑定会话并完成六条确认的桥（后续用例只关心 attach 之后的行为）。
    fn validated_bridge(pid: u32, transport: FakeTransport) -> AttachBridge<FakeTransport> {
        let mut bridge = AttachBridge::new(transport);
        bridge.begin(session_for(pid)).expect("begin");
        bridge
            .validate_target(&confirmed(), Timestamp::now())
            .expect("validate_target");
        bridge
    }

    fn empty_result() -> CollectionResult {
        CollectionResult::empty(CollectionMetadata::new(
            AdapterId::ATTACH,
            SourceKind::Attach,
            "attach",
        ))
    }

    // ───────────────── 两侧同源事实（§8.4 白名单 = Java 分派表）─────────────────

    #[test]
    fn operation_names_match_the_java_dispatch_table() {
        let java = include_str!("../java/com/jpa/bridge/AttachBridge.java");
        let declared: Vec<String> = java
            .lines()
            .filter(|line| line.contains("static final String OP_"))
            .filter_map(|line| line.split_once('='))
            .filter_map(|(_, right)| right.split_once(';'))
            .map(|(literal, _)| literal.trim().trim_matches('"').to_owned())
            .collect();
        let mut rust: Vec<String> = ALLOWED.iter().map(|name| (*name).to_owned()).collect();
        let mut actual = declared.clone();
        rust.sort();
        actual.sort();
        assert_eq!(
            rust, actual,
            "Java 的 OP_* 字面量与 Rust 的 operation 常量不再是同一事实"
        );
        assert_eq!(
            ALLOWED.len(),
            10,
            "§5.3 九条职责 + 心跳/收尾对应的十条白名单"
        );

        // 每条都得真的进了分派链，而不是只声明了常量。
        for name in ALLOWED {
            let anchor = format!("OP_{}.equals(operation)", name.to_ascii_uppercase());
            assert!(java.contains(&anchor), "Java 分派表里找不到 {anchor}");
        }
        assert!(java.contains(&format!(
            "static final String PROTOCOL_VERSION = \"{}\";",
            protocol::PROTOCOL_VERSION
        )));
        assert!(java.contains(&format!(
            "static final String BRIDGE_VERSION = \"{}\";",
            env!("CARGO_PKG_VERSION")
        )));
    }

    #[test]
    fn the_dispatch_table_offers_none_of_the_forbidden_capabilities() {
        let java = include_str!("../java/com/jpa/bridge/AttachBridge.java");
        for name in FORBIDDEN {
            assert!(
                !is_allowed(name),
                "{name} 属于 §8.5 禁止的「任意」能力，不得进白名单"
            );
            assert!(
                !java.contains(&format!("\"{name}\"")),
                "Java 侧出现了禁止能力 {name}"
            );
        }
        // §8.5 第 1 条：桥自己不得执行外部命令。
        assert!(
            !java.contains("ProcessBuilder"),
            "桥不得起子进程执行任意命令"
        );
        assert!(
            !java.contains("Runtime.getRuntime().exec"),
            "桥不得反射执行任意命令"
        );
        // 自 attach（D-154）：不是「没实现」，而是「根本调不到」。
        assert!(
            !java.contains("self_attach"),
            "自 attach 不交付，也不得为它留入口"
        );
        assert!(!is_allowed("self_attach"));
    }

    #[test]
    fn an_operation_outside_the_whitelist_is_refused_without_sending_a_frame() {
        let mut bridge = validated_bridge(1234, FakeTransport::new());
        let outcome = bridge
            .call("r-1", "gc", "gc", Timestamp::now())
            .expect("本端拒绝不是错误");
        let fault = outcome.expect_err("白名单外的操作必须被本端拒");
        assert_eq!(fault.code(), "BRIDGE_DENIED");
        assert!(bridge.transport.seen().is_empty(), "拒绝必须是「根本没发」");
        let refused = bridge
            .ledger()
            .iter()
            .find(|record| record.operation == "gc")
            .expect("拒绝也要进台账，否则§8.4 的审计面看不见");
        assert_eq!(refused.outcome, OperationOutcome::RefusedLocally);
        assert!(refused.ended_at.is_some(), "被拒也是一次有起止的记录");
    }

    // ─────────────────── 拒绝分类（§2.4 + D-153）───────────────────

    #[test]
    fn a_gone_target_is_not_read_as_attach_disabled() {
        // JDK 21 实测：不存在的 PID 抛 AttachNotSupportedException。
        // 按 POC-02 的写法（见名即判禁用）会得到一条「目标开了 DisableAttachMechanism」的假结论。
        let denial = classify_denial(
            "ATTACH_UNSUPPORTED",
            "pid: 999999, state is not ready to participate in attach handshake!",
        );
        assert_eq!(denial, AttachDenial::TargetGone(
            "ATTACH_UNSUPPORTED: pid: 999999, state is not ready to participate in attach handshake!"
                .to_string()
        ));
        assert_eq!(denial.session_state(), SessionState::TargetExited);
    }

    #[test]
    fn disable_attach_mechanism_maps_to_disabled_by_target_verbatim() {
        let raw = "com.sun.tools.attach.AttachNotSupportedException: \
                   Unable to open socket file: target process not responding or HotSpot VM not loaded";
        let denial = classify_denial("ATTACH_DISABLED", raw);
        assert_eq!(denial.label(), "DISABLED_BY_TARGET");
        assert_eq!(
            denial.evidence(),
            format!("ATTACH_DISABLED: {raw}"),
            "证据必须原样保留"
        );
        assert!(denial.is_structural(), "重试无意义：要改的是目标 JVM 参数");
        assert_eq!(denial.session_state(), SessionState::Rejected);
        assert_eq!(
            denial.clone().into_error().kind(),
            jpa_kernel::ErrorKind::PermissionDenied,
            "被目标禁用是策略拒绝，不是采集失败"
        );
    }

    // ─────────── 实测文本档（POC-13 四臂 ⇒ D-163）───────────
    //
    // 下面四串是 2026-12-04 在本机（macOS/aarch64，temurin-21.0.13.1 与 Oracle 8u202）
    // 逐字抓到的 attach 失败原文，四种 PID 状态各一串。它们必须逐字入档而不是转述：
    // 「归因不能只靠文本」这条结论的全部力量就在这些字符串的形状上。

    /// `-XX:+DisableAttachMechanism` 的目标——两代 JDK 同形。
    const MEASURED_DISABLED: &str = "com.sun.tools.attach.AttachNotSupportedException: \
        The VM does not support the attach mechanism";
    /// JDK 21 对「活着的非 JVM」与「不存在的 PID」给的是同一句。
    const MEASURED_JDK21_NOT_READY: &str = "com.sun.tools.attach.AttachNotSupportedException: \
        pid: 55352, state is not ready to participate in attach handshake!";
    /// JDK 8 对「活着的非 JVM」给的是 Linux 上那句「禁用」——跨平台歧义的现场。
    const MEASURED_JDK8_SOCKET_FILE: &str = "com.sun.tools.attach.AttachNotSupportedException: \
        Unable to open socket file: target process not responding or HotSpot VM not loaded";
    /// JDK 8 对未分配 PID。
    const MEASURED_JDK8_NO_SUCH_PROCESS: &str = "java.io.IOException: No such process";

    #[test]
    fn measured_texts_classify_correctly_without_any_evidence() {
        // 只有文本、没有稳定码（旧桥/裸异常）时，实测的禁用原文不得被类名前缀带偏到
        // NOT_SUPPORTED——那条建议是「换个 JDK 臂」，而真正要做的是改目标 JVM 参数。
        assert_eq!(
            classify_denial("BRIDGE_INTERNAL", MEASURED_DISABLED).label(),
            "DISABLED_BY_TARGET"
        );
        assert_eq!(
            classify_denial("ATTACH_UNSUPPORTED", MEASURED_JDK21_NOT_READY).label(),
            "TARGET_GONE"
        );
        assert_eq!(
            classify_denial("ATTACH_IO", MEASURED_JDK8_NO_SUCH_PROCESS).label(),
            "TARGET_GONE"
        );
        // 歧义句在无旁证时保留 Linux 口径（不猜新归因），但它已不再是唯一可能（见下条）。
        assert_eq!(
            classify_denial("ATTACH_DISABLED", MEASURED_JDK8_SOCKET_FILE).label(),
            "DISABLED_BY_TARGET"
        );
    }

    #[test]
    fn out_of_band_evidence_splits_the_ambiguous_socket_file_text() {
        let cases = [
            (
                DenialEvidence {
                    process_alive: true,
                    disable_flag: true,
                },
                "DISABLED_BY_TARGET",
                "活着且带旗标 ⇒ 确实是目标自己关了 attach",
            ),
            (
                DenialEvidence {
                    process_alive: true,
                    disable_flag: false,
                },
                "NOT_ATTACHABLE",
                "活着但无旗标 ⇒ 这 PID 根本不是一台可 attach 的 JVM",
            ),
            (
                DenialEvidence {
                    process_alive: false,
                    disable_flag: false,
                },
                "TARGET_GONE",
                "已经不在了 ⇒ 存活事实优先于任何文本",
            ),
        ];
        for (facts, want, why) in cases {
            assert_eq!(
                classify_denial_with("ATTACH_DISABLED", MEASURED_JDK8_SOCKET_FILE, Some(facts))
                    .label(),
                want,
                "{why}"
            );
        }
    }

    #[test]
    fn evidence_driven_denials_reach_the_session_and_the_error_together() {
        let mut transport = FakeTransport::new();
        transport.denied(
            operation::ATTACH,
            "ATTACH_DISABLED",
            MEASURED_JDK8_SOCKET_FILE,
        );
        let mut bridge = validated_bridge(4321, transport);
        let error = bridge
            .attach_with_evidence(
                "r-1",
                Timestamp::now(),
                Some(DenialEvidence {
                    process_alive: true,
                    disable_flag: false,
                }),
            )
            .expect_err("PID 不是 JVM，attach 不可能成功");
        assert_eq!(
            error.kind(),
            jpa_kernel::ErrorKind::InvalidInput,
            "交错了对象是输入错误，不是策略拒绝"
        );
        assert_eq!(bridge.state(), Some(SessionState::Rejected));
        // 归因同时进了错误的 operation 与摘要（会话侧的 code 仍是桥自己的 `BRIDGE_DENIED`，
        // 那是已有契约：它记「桥回了一帧 denied」，归因记在上层拿到的 JpaError 里）。
        assert!(
            error.summary().contains("Unable to open socket file"),
            "原文不得被改写：{}",
            error.summary()
        );
        assert!(
            format!("{error}").contains("operation=NOT_ATTACHABLE"),
            "归因必须随错误一起传出去：{error}"
        );
        let session = bridge.session().expect("会话已绑定");
        let recorded = session.error.clone().expect("拒绝理由必须落进会话");
        assert!(
            recorded.message.contains("Unable to open socket file"),
            "原文仍须逐字保留：{}",
            recorded.message
        );
        assert!(session.is_well_formed());
    }

    #[test]
    fn permission_denied_requires_a_real_eacces() {
        for (code, message) in [
            ("PERMISSION_DENIED", "attach failed: EACCES"),
            ("ATTACH_IO", "Operation not permitted"),
        ] {
            assert_eq!(
                classify_denial(code, message).label(),
                "PERMISSION_DENIED",
                "{message} 是真权限错误"
            );
        }
        // 反例：没有权限证据的失败不得被猜成权限拒绝（ADR-003 D6）。
        assert_eq!(
            classify_denial("ATTACH_IO", "unexpected internal state").label(),
            "OTHER"
        );
    }

    #[test]
    fn a_missing_attach_provider_is_not_supported_on_this_arm() {
        let denial = classify_denial(
            "ATTACH_UNSUPPORTED",
            "cannot load com.sun.tools.attach.VirtualMachine",
        );
        assert_eq!(denial.label(), "NOT_SUPPORTED");
        assert_eq!(
            denial.clone().into_error().kind(),
            jpa_kernel::ErrorKind::UnsupportedVersion
        );
    }

    #[test]
    fn a_denial_that_reaches_the_bridge_lands_the_matching_session_state() {
        let mut transport = FakeTransport::new();
        transport.denied(
            operation::ATTACH,
            "ATTACH_DISABLED",
            "DisableAttachMechanism in effect",
        );
        let mut bridge = validated_bridge(4321, transport);
        let error = bridge
            .attach("r-1", Timestamp::now())
            .expect_err("被禁用的目标不可能 attach 成功");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::PermissionDenied);
        assert_eq!(bridge.state(), Some(SessionState::Rejected));
        assert!(!bridge.is_attached());
        let session = bridge.session().expect("会话已绑定");
        let error = session.error.clone().expect("拒绝理由必须落进会话");
        assert!(
            error.message.contains("DisableAttachMechanism"),
            "目标原文不得被改写：{}",
            error.message
        );
        assert!(session.is_well_formed());
    }

    #[test]
    fn a_transport_failure_terminates_the_session_as_failed() {
        let mut transport = FakeTransport::new();
        transport.transport_down(operation::ATTACH);
        let mut bridge = validated_bridge(4321, transport);
        bridge
            .attach("r-1", Timestamp::now())
            .expect_err("桥崩了不是成功");
        assert_eq!(bridge.state(), Some(SessionState::Failed));
        assert!(!bridge.is_attached());
    }

    // ─────────────────── 目标绑定（§4.4 第 2 条）───────────────────

    #[test]
    fn a_bridge_reporting_another_pid_is_never_silently_adopted() {
        let mut transport = FakeTransport::new();
        transport.ok(operation::ATTACH, identity_of(9999));
        let mut bridge = validated_bridge(1234, transport);
        let error = bridge
            .attach("r-1", Timestamp::now())
            .expect_err("会话绑的是 1234，桥报 9999 就是换目标");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::CorruptedData);
        assert_eq!(bridge.state(), Some(SessionState::TargetExited));
        assert_eq!(
            bridge.session().expect("会话").process_id,
            1234,
            "会话不得被改写"
        );
        assert!(!bridge.is_attached());
    }

    #[test]
    fn a_second_begin_cannot_replace_an_active_session() {
        let mut bridge = validated_bridge(1234, FakeTransport::new());
        let error = bridge
            .begin(session_for(5678))
            .expect_err("活动会话不可静默替换");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::InvalidInput);
        assert_eq!(bridge.session().expect("会话").process_id, 1234);
    }

    #[test]
    fn a_target_that_needs_reselection_sends_no_frame() {
        let mut transport = FakeTransport::new();
        transport.ok(operation::ATTACH, identity_of(1234));
        let mut bridge = AttachBridge::new(transport);
        bridge.begin(session_for(1234)).expect("begin");
        let reselect = TargetConfirmation {
            checks: Vec::new(),
            verdict: ConfirmationVerdict::NeedsUserReselect(
                "启动时刻只能证伪不能证实（秒级）".to_string(),
            ),
        };
        bridge
            .validate_target(&reselect, Timestamp::now())
            .expect("落 Rejected 不是错误");
        assert_eq!(bridge.state(), Some(SessionState::Rejected));
        assert_eq!(
            bridge
                .session()
                .expect("会话")
                .error
                .clone()
                .expect("理由")
                .code,
            "NEEDS_USER_RESELECT"
        );
        assert!(bridge.ledger().is_empty(), "确认未过就不得发出任何帧");
    }

    #[test]
    fn a_session_with_no_pid_cannot_be_begun() {
        let mut bridge = AttachBridge::new(FakeTransport::new());
        let error = bridge
            .begin(session_for(0))
            .expect_err("没有寻址值的会话不可能前进");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::InvalidInput);
        assert_eq!(bridge.state(), None);
    }

    #[test]
    fn attach_requires_a_confirmed_session_first() {
        let mut bridge = AttachBridge::new(FakeTransport::new());
        bridge.begin(session_for(1234)).expect("begin");
        let error = bridge
            .attach("r-1", Timestamp::now())
            .expect_err("跳过六条确认的 attach 就是§5.5 末句禁止的「直接信任 PID」");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::InvalidInput);
    }

    // ─────────────────── detach（§4.4 第 3/6 条）───────────────────

    #[test]
    fn a_detach_failure_lands_detach_failed_with_an_error() {
        let mut transport = FakeTransport::new();
        transport.ok(operation::ATTACH, identity_of(1234)).denied(
            operation::DETACH,
            "DETACH_FAILED",
            "detach: java.io.IOException",
        );
        let mut bridge = validated_bridge(1234, transport);
        bridge.attach("r-1", Timestamp::now()).expect("attach");
        let error = bridge
            .detach("r-2", Timestamp::now())
            .expect_err("detach 失败不得伪装成成功");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::InternalFailure);
        assert_eq!(bridge.state(), Some(SessionState::DetachFailed));
        let session = bridge.session().expect("会话");
        assert!(
            session.is_well_formed(),
            "DetachFailed 无 error 就是违规形状"
        );
        assert!(!session.state.is_success(), "DetachFailed 永远不是成功");
        match bridge.detach_record().expect("detach 结论") {
            DetachRecord::Failed { error, .. } => {
                assert_eq!(error.code, "BRIDGE_DENIED");
            }
            other => panic!("应记为 Failed，实得 {other:?}"),
        }
    }

    #[test]
    fn detaching_before_attach_is_recorded_as_not_attached() {
        // 没 attach 过就没有东西可回收：既不是成功也不是失败（§4.4 第 6 条的「记录」）。
        let mut bridge = validated_bridge(1234, FakeTransport::new());
        bridge.detach("r-1", Timestamp::now()).expect("no-op");
        assert_eq!(
            bridge.detach_record(),
            Some(&DetachRecord::NotAttached),
            "不得把「本就没挂」记成已回收"
        );
        assert_eq!(bridge.state(), Some(SessionState::Validating), "未推状态");
        assert!(
            bridge.transport.seen().is_empty(),
            "未 attach 就不该发 detach 帧"
        );
    }

    #[test]
    fn detaching_a_detached_bridge_does_not_send_a_second_frame() {
        let mut transport = FakeTransport::new();
        transport
            .ok(operation::ATTACH, identity_of(1234))
            .ok(operation::DETACH, json!({"detached": "detached"}));
        let mut bridge = validated_bridge(1234, transport);
        bridge.attach("r-1", Timestamp::now()).expect("attach");
        bridge.detach("r-3", Timestamp::now()).expect("detach");
        bridge
            .complete(empty_result(), Timestamp::now())
            .expect("complete");
        let frames = bridge.transport.seen().len();
        bridge
            .detach("r-3", Timestamp::now())
            .expect("终态上再 detach 只能被拒或被记为 NotAttached");
        assert_eq!(bridge.transport.seen().len(), frames, "幂等：不得重复发帧");
    }

    #[test]
    fn the_happy_path_reaches_completed_through_detaching() {
        let mut transport = FakeTransport::new();
        transport
            .ok(operation::ATTACH, identity_of(1234))
            .ok(
                operation::GET_AGENT_PROPERTIES,
                json!({
                    "properties": {LOCAL_CONNECTOR_ADDRESS_KEY: "service:jmx:rmi:///jndi/rmi://localhost:0/jmxrmi"},
                    "has_local_connector": true
                }),
            )
            .ok(operation::DETACH, json!({"detached": "detached"}));
        let mut bridge = validated_bridge(1234, transport);
        let info = bridge.attach("r-1", Timestamp::now()).expect("attach");
        assert_eq!(info.target_pid, 1234);
        assert_eq!(info.bridge_pid, Some(4242));
        let props = bridge
            .agent_properties("r-2", Timestamp::now())
            .expect("属性");
        assert!(props.has_local_connector());
        bridge.detach("r-3", Timestamp::now()).expect("detach");
        bridge
            .complete(empty_result(), Timestamp::now())
            .expect("complete");
        assert_eq!(bridge.state(), Some(SessionState::Completed));
        assert!(bridge.detach_record().expect("结论").is_done());
        assert!(bridge.session().expect("会话").is_well_formed());
        assert!(bridge.unfinished_operations().is_empty());
    }

    #[test]
    fn every_sent_operation_records_start_and_end() {
        let mut transport = FakeTransport::new();
        transport.ok(operation::ATTACH, identity_of(1234)).ok(
            operation::GET_SYSTEM_PROPERTIES,
            json!({"properties": {}, "count": 0}),
        );
        let mut bridge = validated_bridge(1234, transport);
        bridge.attach("r-1", Timestamp::now()).expect("attach");
        bridge
            .require_attached(operation::GET_SYSTEM_PROPERTIES)
            .expect("已 attach");
        bridge
            .call(
                "r-2",
                operation::GET_SYSTEM_PROPERTIES,
                "r-2",
                Timestamp::now(),
            )
            .expect("call")
            .expect("ok");
        assert_eq!(bridge.ledger().len(), 2, "§4.4 第 4 条：每个操作都要记起止");
        for record in bridge.ledger() {
            assert!(record.ended_at.is_some(), "{} 没收尾", record.operation);
            assert_eq!(record.outcome, OperationOutcome::Succeeded);
        }
        assert!(bridge.unfinished_operations().is_empty());
    }

    #[test]
    fn a_terminal_session_accepts_no_further_transition() {
        let mut transport = FakeTransport::new();
        transport
            .ok(operation::ATTACH, identity_of(1234))
            .ok(operation::DETACH, json!({"detached": "detached"}));
        let mut bridge = validated_bridge(1234, transport);
        bridge.attach("r-1", Timestamp::now()).expect("attach");
        bridge.detach("r-2", Timestamp::now()).expect("detach");
        bridge
            .complete(empty_result(), Timestamp::now())
            .expect("complete");
        assert!(
            bridge.attach("r-3", Timestamp::now()).is_err(),
            "终态不可复活"
        );
        assert!(bridge
            .terminate(SessionState::Failed, None, Timestamp::now())
            .is_err());
        assert_eq!(bridge.state(), Some(SessionState::Completed));
    }

    // ─────────────────── Agent 加载（§6.3/§6.4/§6.6）───────────────────

    #[test]
    fn an_unverified_agent_artifact_is_never_sent() {
        let mut transport = FakeTransport::new();
        transport.ok(operation::ATTACH, identity_of(1234)).ok(
            operation::LOAD_AGENT,
            json!({"loaded": true, "delivered_only": true}),
        );
        let mut bridge = validated_bridge(1234, transport);
        bridge.attach("r-1", Timestamp::now()).expect("attach");
        let artifact = AgentArtifact::unverified(AGENT_JAR);
        assert!(!artifact.is_loadable());
        let error = bridge
            .load_agent("r-2", &artifact, Timestamp::now())
            .expect_err("§6.4 末句：不允许加载未经验证的 JAR");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::PermissionDenied);
        assert!(
            !bridge
                .transport
                .seen()
                .contains(&operation::LOAD_AGENT.to_string()),
            "未验证就发帧等于把两道闸门全交给调用方自觉"
        );
        assert_eq!(
            bridge
                .ledger()
                .iter()
                .find(|record| record.operation == operation::LOAD_AGENT)
                .expect("拒也要记")
                .outcome,
            OperationOutcome::RefusedLocally
        );
    }

    #[test]
    fn a_fully_verified_artifact_reports_no_gaps() {
        let artifact = AgentArtifact {
            path: PathBuf::from(AGENT_JAR),
            sha256: Some("a".repeat(64)),
            exists: true,
            manifest_ok: true,
            compatible: true,
            trusted: true,
            approved: true,
            agent_version: Some("1.0.0".to_string()),
            config_version: Some("3".to_string()),
            options: BTreeMap::new(),
        };
        assert!(
            artifact.verification_gaps().is_empty(),
            "九项全齐才叫验证通过"
        );
        assert!(artifact.is_loadable());
        assert_eq!(
            artifact.render_options().expect("渲染"),
            "agentVersion=1.0.0;configVersion=3"
        );
    }

    #[test]
    fn an_unverified_artifact_lists_every_gap_instead_of_a_bare_no() {
        // §6.4 末句「验证失败时提供明确的失败原因」：只给一个 bool 就让调用方只能猜。
        let artifact = AgentArtifact::unverified(AGENT_JAR);
        let gaps = artifact.verification_gaps();
        // 绝对路径这一条已满足，剩下的八处全缺。
        assert_eq!(gaps.len(), 8, "八处前置逐条列出，实得 {gaps:?}");
        assert!(gaps.iter().any(|gap| gap.contains("SHA-256")));
        assert!(gaps.iter().any(|gap| gap.contains("授权")));
        assert!(gaps.iter().any(|gap| gap.contains("Configuration Version")));
        // 相对路径是单独一条：它会在桥的 CWD 上解析成另一个文件。
        let relative = AgentArtifact::unverified("agent.jar");
        let relative_gaps = relative.verification_gaps();
        assert_eq!(relative_gaps.len(), 9, "相对路径多出一条缺口");
        assert!(relative_gaps[0].contains("绝对路径"));
    }

    #[test]
    fn agent_options_reject_separator_bearing_keys() {
        let mut artifact = AgentArtifact {
            options: BTreeMap::from([("evil;x=1".to_string(), "y".to_string())]),
            ..AgentArtifact::unverified(AGENT_JAR)
        };
        artifact.approved = true;
        artifact.sha256 = Some("b".repeat(64));
        artifact.exists = true;
        artifact.manifest_ok = true;
        artifact.compatible = true;
        artifact.trusted = true;
        artifact.agent_version = Some("1.0.0".to_string());
        artifact.config_version = Some("7".to_string());
        assert!(artifact.is_loadable());
        let error = artifact
            .render_options()
            .expect_err("§6.6：键名含分隔符就是注入额外字段");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::InvalidInput);
    }

    #[test]
    fn starting_the_local_agent_is_reported_as_target_impact() {
        let mut transport = FakeTransport::new();
        transport.ok(operation::ATTACH, identity_of(1234)).ok(
            operation::START_LOCAL_MANAGEMENT_AGENT,
            json!({"started": true, "method": "startLocalManagementAgent"}),
        );
        let mut bridge = validated_bridge(1234, transport);
        assert!(!bridge.started_agent(), "未起代理之前不得预先报告影响");
        bridge.attach("r-1", Timestamp::now()).expect("attach");
        bridge
            .start_local_management_agent("r-2", Timestamp::now())
            .expect("startLocal");
        assert!(bridge.started_agent(), "在目标里起了服务就必须上报");
    }

    // ─────────────────── 响应门禁（§5.5 九项）───────────────────

    #[test]
    fn a_mismatched_request_id_is_never_read_as_the_answer() {
        let request = protocol::request("r-1", operation::PING, json!({}));
        let mut response = protocol::ok_response(&request, json!({"alive": true}));
        response.request_id = "r-other".to_string();
        let fault =
            AttachBridge::<FakeTransport>::gate(&request, &response).expect_err("回显不符就是串线");
        assert_eq!(fault.code(), "REQUEST_ID_MISMATCH");
        assert!(!fault.is_terminal_for_bridge(), "串线不等于桥崩");
    }

    #[test]
    fn a_success_without_result_is_an_empty_result_not_an_empty_answer() {
        let request = protocol::request("r-1", operation::DETACH, json!({}));
        let mut response = protocol::ok_response(&request, json!({}));
        response.result = None;
        assert_eq!(
            AttachBridge::<FakeTransport>::gate(&request, &response)
                .expect_err("成功却没结果")
                .code(),
            "EMPTY_RESULT"
        );
    }

    #[test]
    fn a_contradictory_frame_is_rejected_before_its_payload() {
        let request = protocol::request("r-1", operation::PING, json!({}));
        let mut response = protocol::error_response(&request, "PARTIAL", "失败却有部分结果");
        response.partial = Some(protocol::BridgePartial {
            collected: 0,
            missing: 3,
            reason: Some("heap segment unreadable".to_string()),
        });
        assert_eq!(
            AttachBridge::<FakeTransport>::gate(&request, &response)
                .expect_err("语义矛盾的帧不可信")
                .code(),
            "CONTRADICTORY_PARTIAL"
        );
    }

    #[test]
    fn a_missing_identity_field_is_not_filled_with_a_default() {
        let partial = json!({"target_pid": 1234, "jvm_version": "21.0.5"});
        let error = AttachInfo::parse(&partial).expect_err("缺字段不填默认值");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::CorruptedData);
    }

    #[test]
    fn a_negative_target_pid_is_corruption_not_a_reusable_number() {
        let weird = json!({
            "target_pid": -1,
            "jvm_version": "21.0.5",
            "target_started_at_ms": 0,
            "bridge_major": 21,
            "bridge_version": "0.5.0",
            "protocol_version": "1.0"
        });
        assert_eq!(
            AttachInfo::parse(&weird)
                .expect_err("负 PID 不可能是寻址值")
                .kind(),
            jpa_kernel::ErrorKind::CorruptedData
        );
    }

    // ─────────────────── 超时与配置 ───────────────────

    #[test]
    fn a_zero_timeout_forbids_the_operation_instead_of_making_it_unbounded() {
        let timeouts = AttachTimeouts {
            attach: Duration::ZERO,
            ..AttachTimeouts::defaults()
        };
        let error = timeouts.validate().expect_err("0 不等于不限");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::InvalidInput);
        assert!(AttachTimeouts::defaults().validate().is_ok());
    }

    #[test]
    fn the_local_connector_key_is_the_same_string_the_jmx_bridge_writes() {
        // 两处各自拼一遍就会在某个 JDK 版本上默默失效：这里钉住字面量同源。
        let java = include_str!("../../collector-jmx/java/com/jpa/bridge/JmxBridge.java");
        assert!(java.contains(&format!("\"{LOCAL_CONNECTOR_ADDRESS_KEY}\"")));
        let attach_java = include_str!("../java/com/jpa/bridge/AttachBridge.java");
        assert!(attach_java.contains(&format!("\"{LOCAL_CONNECTOR_ADDRESS_KEY}\"")));
    }

    #[test]
    fn the_shared_json_codec_is_still_the_same_bytes_in_both_bridges() {
        // collector 五兄弟互不可见（依赖禁边），所以 `Json.java` 只能两份副本。
        // 副本会分叉，而分叉的后果是「同一个响应行，JMX 桥解得开、attach 桥解不开」
        // ——以 byte 相等钉住它，至少不会默默演化。
        let here = include_str!("../java/com/jpa/bridge/Json.java");
        let jmx = include_str!("../../collector-jmx/java/com/jpa/bridge/Json.java");
        assert_eq!(
            here, jmx,
            "两份 Json.java 已经分叉：两个桥对「什么叫合法 JSON」不再是同一套定义"
        );
    }

    // ───────────── get_info / list_jvms 的缺项口径 ─────────────

    #[test]
    fn a_get_info_without_attach_available_is_none_not_false() {
        // 把「桥没答」读成 false，POC-13 的数据档就会多出一条「本机不支持」的伪结论。
        let mut transport = FakeTransport::new();
        transport.ok(operation::GET_INFO, identity_of(4321));
        let mut bridge = validated_bridge(4321, transport);
        let info = bridge.info("r-info", Timestamp::now()).expect("info");
        assert_eq!(
            info.attach_available, None,
            "identity_of 没写 attach_available，必须是 None"
        );
    }

    #[test]
    fn a_jre_only_host_reports_attach_available_false_and_that_is_a_real_answer() {
        let mut transport = FakeTransport::new();
        let mut payload = identity_of(4321);
        if let jpa_collector_core::json::Value::Object(map) = &mut payload {
            map.insert(
                "attach_available".to_string(),
                jpa_collector_core::json::Value::Bool(false),
            );
        }
        transport.ok(operation::GET_INFO, payload);
        let mut bridge = validated_bridge(4321, transport);
        let info = bridge.info("r-info", Timestamp::now()).expect("info");
        assert_eq!(
            info.attach_available,
            Some(false),
            "false 是业务答案（这台 JDK 没有 attach 能力），与缺项不同"
        );
    }

    #[test]
    fn a_list_jvms_row_without_pid_fails_the_whole_call() {
        // 留一个空 PID 的候选，下一句「目标不在列表里」就不再可信。
        let mut transport = FakeTransport::new();
        transport.ok(
            operation::LIST_JVMS,
            json!({"jvms": [{"display_name": "app.jar"}], "count": 1}),
        );
        let mut bridge = validated_bridge(4321, transport);
        let error = bridge
            .list_jvms("r-list", Timestamp::now())
            .expect_err("缺 pid 不能补空串");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::CorruptedData);
    }

    #[test]
    fn list_jvms_keeps_a_blank_display_name_but_still_needs_the_pid() {
        // `jps` 对无主类进程就报空 displayName，默认 provider 名也是空串——那不该丢一台 JVM。
        let mut transport = FakeTransport::new();
        transport.ok(
            operation::LIST_JVMS,
            json!({"jvms": [{"pid": "4321"}], "count": 1}),
        );
        let mut bridge = validated_bridge(4321, transport);
        let rows = bridge
            .list_jvms("r-list", Timestamp::now())
            .expect("list_jvms");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].pid, "4321");
        assert_eq!(rows[0].display_name, "");
        assert_eq!(rows[0].provider_name, "");
    }

    #[test]
    fn list_jvms_accepts_a_numeric_pid_without_dropping_the_row() {
        // `VirtualMachineDescriptor::id()` 是字符串，但桥的序列化写法会变；
        // 因为引号消失就丢掉一台 JVM，是把实现细节当成了数据有效性。
        let mut transport = FakeTransport::new();
        transport.ok(
            operation::LIST_JVMS,
            json!({"jvms": [{"pid": 4321}], "count": 1}),
        );
        let mut bridge = validated_bridge(4321, transport);
        let rows = bridge
            .list_jvms("r-list", Timestamp::now())
            .expect("list_jvms");
        assert_eq!(rows[0].pid, "4321");
    }

    #[test]
    fn info_and_list_jvms_do_not_require_attach_but_refuse_a_finished_session() {
        // §5.3 第 1/2 条都在 attach 之前；但会话已终态就不能再发帧（否则台账里
        // 会出现挂在已完成会话名下的操作）。
        let mut transport = FakeTransport::new();
        transport.ok(operation::GET_INFO, identity_of(4321));
        transport.ok(
            operation::LIST_JVMS,
            json!({"jvms": [{"pid": "4321"}], "count": 1}),
        );
        let mut bridge = validated_bridge(4321, transport);
        assert!(bridge.info("r-1", Timestamp::now()).is_ok());
        assert!(bridge.list_jvms("r-2", Timestamp::now()).is_ok());
        assert_eq!(
            bridge.state(),
            Some(SessionState::Validating),
            "这两个操作不该把会话推离 Validating"
        );
    }
}
