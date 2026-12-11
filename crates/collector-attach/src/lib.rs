//! `jpa-collector-attach` —— JVM 进程发现、Attach 通道、能力探测与 Thread Dump 采集
//! （JPA-ADR-003 D2、JPA-03-004 §5.5、JPA-02-005 §6；P7 计划 §Stage 1 建档、
//! §Stage 5 落地实现；WP-P7-001 / WP-P7-002 / WP-P7-004 / WP-P7-009）。
//!
//! # 本 crate 当前的交付状态
//!
//! **Stage 1 脚手架**：不交付任何类型。Stage 5 交付的模块清单：
//!
//! | 模块 | 内容 | 规范锚点 |
//! |---|---|---|
//! | `discovery.rs` | 多路枚举（`ps` / `jps` / `/proc` 臂 / `libattach`）+ 身份分量组 + 不一致降级 | `JPA-ADR-003 D2`、计划 §Stage 5 |
//! | `identity.rs` | PID 复用与二次身份校验（不得直接信任请求里的 PID） | `JPA-03-004 §5.5` |
//! | `capabilities.rs` | `CapabilityKind::ALL` 16 项逐个探测并写 `capability_profile` | `JPA-09-004 §16.4`、`JPA-ADR-008` |
//! | `attach.rs` | `VirtualMachine.attach/detach/getAgentProperties/loadAgent/getManagementAgent().startLocal()` | `JPA-03-004 §5.4` |
//! | `transport.rs` | 真桥子进程传输（按操作分档超时 + 不留僵尸） | `JPA-03-004 §4.4` 第 5 条 |
//! | `thread_dump.rs` | **双通道**：`jcmd Thread.print` 与 `jstack -l`，两通道差分进断言 | 计划 §Stage 5 |
//!
//! # 四条已核实事实（不是推测，写错就是把结论造假）
//!
//! 1. **身份不只依赖 PID**：PID 会复用。分量组 = pid + 启动时刻高精度 + 可执行路径 +
//!    命令行摘要 + JVM 版本串；多路不一致时**降级为 UNKNOWN 并披露分歧**，不得猜。
//! 2. **`jcmd Thread.print` 不输出 ownable synchronizers**，只有 `jstack -l` 才有
//!    （已核实）。因此双通道不是冗余：缺段必须读 ABSENT，不能读成「没有可拥有同步器」。
//! 3. **权限失败必须真拿到 `EACCES` 才写 `PermissionDenied`**（`domain::capability`
//!    既有注释的硬约束）。本机是同 uid 单用户，天然拿不到 EACCES ⇒ 权限类用例走
//!    **构造面**（不存在 PID、无权限路径、`DisableAttachMechanism`），不靠制造真实
//!    EACCES（计划 §Assumptions 第 4 条）。
//! 4. **容器维度本机 Docker daemon 未运行** ⇒ 读 `UNAVAILABLE` + reason
//!    （`UnavailableReason::ServiceNotRunning`，**不是** 计划 §Stage 5 写的
//!    `EnvironmentRestricted`——该变体在代码里不存在，见 P7 入口文档 **D-113**）；
//!    既不得标为不支持，也不得跳过。
//!
//! # 依赖纪律
//!
//! 只允许 `jpa-collector-core` + `jpa-kernel` + `jpa-domain` + `libc`；
//! **不得内嵌 JVMTI 本体**（agent 归 `jpa-agent-jvmti`，只以文件路径装载，
//! 依赖图里不得出现该包名）；**不得依赖 parser-***（Thread Dump 的解析在
//! `jpa-parser-thread-dump`，由 application 编排）。

// ───────────────────────────── Stage 5 模块 ─────────────────────────────

/// 身份分量组 + 四步归并判定 + Attach 前六条目标确认。
///
/// 归并判定落本 crate 而非 ADR-003 D2 字面写的 `jpa-kernel`/`jpa-domain`，理由与偏离
/// 登记（**D-149**）见模块头；四步里的三处口径裁定登记为 **D-150**。
pub mod identity;

/// 多路发现（`ps` / `jcmd -l` / `/proc`）+ 候选识别 + 分歧披露。
///
/// 命中差必须**呈现**而不是取并集：POC-02 实测 `jcmd -l` 看不到禁用 attach 的实例，
/// 而那正是最需要被诊断的一类。
pub mod discovery;

/// 能力探测：`CapabilityKind::ALL` 16 项逐个探测并写 `CapabilityProfile`。
///
/// 三条硬纪律：权限失败**真拿到 EACCES 才写** `PermissionDenied`；未探测 ≠ 不支持；
/// 探测**零副作用**（不执行 `start_local` / `heap_dump` / `JFR.start` / `agent_load`）。
pub mod capabilities;

/// Attach 通道编排：`VirtualMachine.attach/detach/getAgentProperties/loadAgent/startLocalManagementAgent`
/// 的 Rust 侧会话编排（计划 §Stage 5 WP-P7-004）。
///
/// 四条硬纪律：未知操作默认拒绝（§8.4）、§8.5 六类「任意」能力一个都不提供、
/// detach 失败不得伪装成成功（§4.4 第 6 条）、PID 只是寻址值而非身份（§5.5 末句）。
pub mod attach;

/// 真桥子进程的传输层（[`attach::AttachTransport`] 的 `std::process` 实现）。
///
/// 与 `collector-jmx::transport` 是两份副本而非一处引用：计划 §Stage 1 把 collector
/// 五兄弟设为互不可见，JMX 通道出故障不得连带把 attach 通道一起拖停。三处**有意**
/// 差异（超时按操作分档 / 写失败保留 stderr 原文 / 不接受 `--pid`）见模块头。
pub mod transport;

/// 双通道 Thread Dump 采集（WP-P7-009）：`jcmd Thread.print` 与 `jstack`，
/// 逐通道只产「段落存在性计数 + 原文」，**不解析**（解析归 `jpa-parser-thread-dump`）。
///
/// 关键事实：`Locked ownable synchronizers` 由 **`-l`** 决定而不是由命令决定
/// （本机四路单变量实测 0/15/0/15），所以缺段读 ABSENT 的挂靠点是「缺 `-l`」。
pub mod thread_dump;

/// 测试替身（脚本化命令源）；四个模块共用一份，避免「未命中时默认什么」在各处漂移。
#[cfg(test)]
pub(crate) mod testing;
