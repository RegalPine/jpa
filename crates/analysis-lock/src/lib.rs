//! `jpa-analysis-lock` —— 锁分析（JPA-04-007 线程与锁分析规范 §8~§10）。
//!
//! ## 本 crate 当前的交付状态
//!
//! **Stage 4 已实装**：下列三个模块均为可用件，不是空壳。本 crate 只交付
//! 「依赖面 + 分层纪律 + 锁侧算法」三件事；WP-P6-004~006 的前置是 GAP-1 补齐
//! （RTM §4 第 3 条硬门禁），该封锁点已在 P6 Stage 0.1 解除
//! （`JPA-P6-入口门禁判定与合规偏差.md §2`）。
//!
//! | WP | 主题 | 模块 | 交付轮 |
//! |---|---|---|---|
//! | WP-P6-004 | **三源归一**：JFR / Thread Dump 文本 / ownable synchronizers | `normalize.rs` | Stage 4（已交付） |
//! | WP-P6-005 | 等待时间 / 持有时间 / 竞争热点（§9.1 四口径） | `contention.rs` | Stage 4（已交付） |
//! | WP-P6-006 | 锁依赖图（锁 → 持有者 → 等待者） | `graph.rs` | Stage 4（已交付） |
//!
//! ## 三源归一的已核实事实（POC-12 同窗共采，逐条决定实现形态）
//!
//! 1. **JFR 侧分类不在本 crate 做**：`jdk.JavaMonitorEnter` / `jdk.JavaMonitorWait` /
//!    `jdk.ThreadPark` 的事件分类**已经**由 `parser-jfr::normalizer` 落好，本 crate
//!    只接已落库的 domain 对象——不得为了拿 JFR 事件而依赖 `parser-*`（守护第 2 子断言）。
//! 2. **Thread Dump 文本的三种句式不同源**：`waiting to lock`（monitor 争用）、
//!    `locked`（持有）、`- parking on condition`（AQS/Condition）。三者不得归成一条正则。
//! 3. **ownable synchronizers 只有 `jstack -l` 才输出**：这是 POC-12 实测事实
//!    （jcmd 臂 ownable 段数 **0**、`-l` 臂各 **1 条**）。缺段必须读 **ABSENT**，
//!    读成 0 会让 `ReentrantLock` 的持有者凭空消失，进而把「有环」误判成「无环」。
//!
//! ## 四口径与不外推（`JPA-04-007 §9.1`）
//!
//! `lock_contention.caliber` 列记录口径归属。快照型来源（Thread Dump）**只能给区间
//! 下界**，不得外推成长期结论——「单次线程快照不能证明持续锁竞争」
//! （`JPA-02-006 §21.4` 第 5 条）。跨来源合并时四口径必须并存而不是取平均：
//! JFR 给精确时长、快照给存在性下界，两者是不同性质的数。
//!
//! ## 两条硬约束住在类型里而不是注释里
//!
//! `LockContention.owner_thread_id` **可空**（§21.4 第 2 条「Lock Owner 允许未知」）、
//! `evidence` **非空**（`JPA-04-007 §17` 约束 2 是落库前置条件）。两者由 Stage 2 的
//! domain 类型 + `crates/domain/tests/serde_contract.rs` 钉住，不由本 crate 自觉。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

pub mod contention;
pub mod graph;
pub mod normalize;
