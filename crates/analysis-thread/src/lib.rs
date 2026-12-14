//! `jpa-analysis-thread` —— 线程分析（JPA-04-007 线程与锁分析规范 §5~§12）。
//!
//! ## 本 crate 当前的交付状态
//!
//! **Stage 4 已实装**：五个算法模块（`lifecycle` / `virtual_threads` / `pool` / `wait_graph` /
//! `deadlock`）均已落地，护栏与验收见下方两张表。建档理由与 P5 的 `analysis-gc` 同构：
//! `JPA-09-003 §4.6` 已为线程分析
//! 单列职责行，且 WP-P3-010 / WP-P3-011 是 1.3.0「基础死锁」承诺项的直接底座（P6
//! 计划口径 **O2**：遗留包并入本 crate，不再挂 BACKLOG）。
//!
//! | WP | 主题 | 模块 | 交付轮 |
//! |---|---|---|---|
//! | WP-P6-001 | 创建/运行/等待/阻塞/结束事件流；双快照差分推状态迁移 | `lifecycle.rs` | Stage 4.1（已交付） |
//! | WP-P6-002 | Virtual / Carrier / Mount / Pinning；`MountInterval` 区间建模 | `virtual_threads.rs` | Stage 4.1（已交付） |
//! | WP-P6-003 | 容量 / 排队 / 活跃 / 饱和度 | `pool.rs` | Stage 4.2（已交付） |
//! | **WP-P3-010** | 线程等待关系 + 锁拥有关系模型（**补交**） | `wait_graph.rs` | Stage 4.2（已交付） |
//! | **WP-P3-011** | 等待图环检测 + 逐跳证据 + 结论分级（**补交**） | `deadlock.rs` | Stage 4.3（已交付） |
//!
//! ## 四条语义护栏（每条都有机器可检断言，不是偏好）
//!
//! 1. **`RUNNABLE ≠ 正在消耗 CPU`**：沿用既有 `implies_cpu_running()` 恒 `false` +
//!    遍历断言（`JPA-02-006 §10` / POC-11 实测）。
//! 2. **单次 Thread Dump 只出「死锁候选」，不断言长期阻塞**（`JPA-04-007 §11`、
//!    `JPA-02-006 §21.4` 第 5 条）。采样窗口 ≠ 生命周期（§21.2 第 3 条）。
//! 3. **观测与推断分离**（`JPA-02-006 §3.6`）：状态迁移是推断结果，必须带关联方法与
//!    置信度；`WAITING` 不必然代表锁竞争（§21.4 第 4 条），不得仅凭 `BLOCKED` 建等待边。
//! 4. **缺段读 ABSENT 不读 0**：`jcmd Thread.print` **不输出** `Locked ownable
//!    synchronizers:` 段——POC-12 实测 jcmd 两段 ownable 段数 **0**，`jstack -l` 各
//!    **1 条**（P6 入口文档 R-31 的新增对照）。读成 0 会把「没观测到」伪装成「没持有」。
//!
//! ## 虚拟线程的三条已实测事实（POC-11 §17 补验，写代码前必须知道）
//!
//! 证据：`poc/poc-11-analysis/src/vthread_timing.rs` + `fixtures/threaddump/vp-*.json`。
//!
//! 1. **身份按栈帧判优先**：`VirtualThread.run` / `runContinuation` /
//!    `parkOnCarrierThread` 三帧判虚拟线程；JDK 输出显式 `virtual` 标记时
//!    「优先用标记、缺失退回栈帧」——**两条路径都要有测试**（POC-11 §276）。
//! 2. **tid 交叠是真实存在的**：实测 20↔21、22↔23、24↔25 四例交叠，因此
//!    **禁止**按 tid 区间猜身份（该断言常驻，见 `tests/guardrails.rs` 逐快照复算 13 例）。
//! 3. **单份快照给不出挂载时长**：park/unpark 周期约 700 ms 而快照间隔 2~5 s，
//!    `MOUNT_ATTRIBUTION` 常量已钉住禁令——单份快照只给「挂载中的载体条数」，
//!    pinning 只给下界 + 两种语义上界（P6 入口文档 **R-62**）。
//!    并且 **Carrier 的 CPU 时间不得归给单个虚拟线程**（`JPA-02-006 §21.3` 第 5 条）。
//!
//! ## 验收对账口径（Stage 4.4）
//!
//! POC-11 的 **7 个 mode 分支 / 11 份快照**（`Deadlock.java` 的 switch 分支数，
//! **不是**报告曾误写的 6 种——P6 入口文档 **PD-25**）逐个与 JVM 自述
//! `Found one Java-level deadlock` 对账，必须 **11/11 同真同假**。权威逐数表：
//! `tests/golden/thread/POC-11-deadlock-modes-11-dumps.yaml`；入库夹具侧另有一件
//! `tests/golden/thread/GD-S07-deadlock-wait-graph.yaml`（2 环 / 4 线程 / 逐跳行号）。
//! 两侧行号规则**不同**（GD-S07 同进程两采样 ⇒ `−1`；POC-11 不同进程 ⇒ 号码与锁地址
//! 都变），因此证据定位必须按内容（线程名 + 锁地址 + 边序）而非行号常量。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

// 五个算法模块均为已实装件（WP-P6-001/002/003 + WP-P3-010/011）；`stack_signature`
// 是缺口优化 M1 追加的栈观测层（无新依赖，输入是调用方给的方法名序列），
// `timeline` 是 M3 追加的跨 dump 对比层（只吃调用方折好的事实，不吃解析层类型）。
// 刻意留空而不是先建空模块再填——空 `pub mod` 会让架构守护的源码扫描
// （标识符层面不出现 `jpa_parser_` / 兄弟 analysis）在什么都没有的文件上恒真。
pub mod deadlock;
pub mod lifecycle;
pub mod pool;
pub mod stack_signature;
pub mod timeline;
pub mod virtual_threads;
pub mod wait_graph;
