//! `jpa-collector-core` —— 在线采集层的地基（JPA-09-003 §4.4.1；P7 计划 §Stage 1 建档、
//! §Stage 3 落地实现；WP-P7-003 / 004 / 007 / 008 的公共前置）。
//!
//! # 本 crate 当前的交付状态
//!
//! **这是 Stage 1 的脚手架：只交付依赖面与分层纪律，不交付任何可用类型。**
//! Stage 3 才建五个模块，逐块对应计划 §Stage 3 的清单：
//!
//! | 模块 | 内容 | 规范锚点 | 交付轮 |
//! |---|---|---|---|
//! | `contract.rs` | `Collector` trait、`CollectionRequest`/`CollectionHandle`/`CollectionResult`/`CollectionSession`/`CollectionMetadata`、`AdapterRegistry` | `JPA-09-003 §4.4.1`、`JPA-03-004 §5.4` | Stage 3.1 |
//! | `protocol.rs` | 版本化 JSON Lines 编解码、八字段响应、未知字段保留并计数 | `JPA-03-002 §15.5`、`JPA-03-004 §5.5` | Stage 3.1（fuzz 第 7 目标 `parse_bridge_frame` 同轮） |
//! | `bridge.rs` | Bridge 进程监督：java 定位、classpath、心跳、空闲超时、崩溃不影响目标 JVM | `JPA-03-002 §15.4`、`JPA-09-004 §16` | Stage 3.2 |
//! | `budget.rs` | 复用 `kernel::procres` + `task::resource` 三杠杆，新增在线专属量与丢弃计数 | 计划 §Stage 3、`JPA-09-004 §17.4` | Stage 3.2 |
//! | `lifecycle.rs` | 会话状态机 + 幂等重放 + 取消六径（计划字面为三径，裁定见 **D-130**） | `JPA-05-001 §7.5/§7.6` | Stage 3.3 |
//!
//! # 三条写代码前必须知道的事实（不是推测）
//!
//! 1. **`java` 可执行文件必须由 `"$java" -version` 实校 major**，不得信
//!    `/usr/libexec/java_home` 的返回值：本机实测该命令会把不满足版本请求的 JDK
//!    静默回退成 default JDK（P7 入口文档 §4 环境事实第 1 条）。
//! 2. **帧内度量必须 thread-local**：POC-15 的教训是全局原子量会被并发测试污染，
//!    既造假红又造假绿。所有「单次采集 / 单帧 / 单会话内」的计数用
//!    `thread_local! { Cell<u64> }`，只保留总量走原子，并补反证用例
//!    `bridge_counters_are_thread_local`（计划 §Stage 3 原文）。
//! 3. **Bridge 崩溃不得影响目标 JVM** 是 DoD 硬条件，不是质量目标：Bridge 是独立
//!    JVM 进程，与目标 JVM 之间只有 attach 通道与 JMX 连接，任何 panic 都必须
//!    表现为「一次采集失败 + 一条审计」，不得表现为目标进程退出。
//!
//! # 依赖纪律（三条，被守护测试钉住）
//!
//! 1. 只允许 `jpa-kernel` + `jpa-domain` + `jpa-task`（**只用 `resource` + `core::definition`**，
//!    依据与边界见入口文档 **D-126**）+ serde/serde_json + tokio（见 Cargo.toml）；
//! 2. **不得依赖任何 collector 兄弟包与下游层**（`collectors_do_not_reach_the_downstream_layers`
//!    / `collector_crates_do_not_reach_each_other` 两条新规则）；
//! 3. 本 crate 是 `diagnostics` 唯一可认的 collector（依赖倒置，计划 §Stage 1 表格原文）。

/// Bridge 进程监督：`java` 定位（两级实校）、classpath 拼装、心跳、空闲/运行时长
/// 超时、受控退出与资源回收（Stage 3.2，`JPA-03-002 §15.4 / §15.6 / §15.7`）。
///
/// 监督逻辑对 [`bridge::Supervised`] 泛型，故决策表可用假桥穷举——真起 JVM 的
/// 单测不进 crate 测试面（计划风险表「真 JVM 在线测试不稳定」的落点）。
pub mod bridge;

/// 在线预算：目标 JVM 侧的采样频率/事件速率上限、并行度与丢弃计数
/// （Stage 3.2，计划 §Stage 3 `budget.rs`）。
///
/// 磁盘 / RSS / 句柄三个杠杆全部复用 `kernel::procres` + `task::resource`，
/// 本模块只加在线专属量——「不建第二套预算」的落点（依赖边口径见入口文档 **D-126**）。
pub mod budget;

/// 采集契约：`Collector` trait、请求/句柄/结果/会话/元数据、适配器注册表
/// （Stage 3.1，`JPA-09-003 §4.4.1` 的八项职责）。
///
/// 类型与字段住在 contract，状态转移与幂等住在 `lifecycle`（Stage 3.3 落地）——
/// 这条分界线是刻意的，见 [`contract`] 模块头。
pub mod contract;

/// 会话生命周期：状态机转移表、`request_id` 幂等台账、六径取消
/// （Stage 3.3，`JPA-03-004 §4.3/§4.4`、`JPA-05-001 §7.5/§7.6`）。
///
/// 类型在 [`contract`]、转移边与幂等在本模块——这条分界的理由写在
/// [`lifecycle`] 模块头（计划字面是「取消三径」，规范 §7.6 是六条，裁定为 **D-130**）。
pub mod lifecycle;

/// 版本化 JSON Lines Bridge 协议（Stage 3.1 已交付）。
///
/// 四个兄弟 collector 复用同一份解码：协议版本号、未知字段计数、单行长度上限
/// 只要允许各写一遍，就必然出现四份互相漂移的实现。
pub mod protocol;

/// 兄弟 collector crate 复用同一份 JSON 实现的唯一入口。
///
/// 计划 §Stage 1 的依赖表只给 `collector-core` 开了 serde/serde_json 外部依赖位，
/// `collector-jmx` / `-attach` / `-jfr` 三家的允许组合里没有它们。Bridge 协议
/// （Stage 3 `protocol.rs`）是**全族共用**的一处解码，复导出可以让协议版本号、
/// 未知字段计数、单行长度上限这些纪律只存在一份，而不是在四个 collector 里各写
/// 一遍——那正是本仓库 R-17 反复出现的形状（文档与实现分两处演进）。
///
/// 用法：`jpa_collector_core::json::Value`。
pub use serde_json as json;
