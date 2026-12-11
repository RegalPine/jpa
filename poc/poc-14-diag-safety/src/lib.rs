//! POC-14 的 **D/E 臂**——JVMTI 诊断 agent 的**独立复测**面（`JPA-09-004 §17.5`、
//! 计划 §Stage 7 第 5 条「本 Stage 附带补验」）。
//!
//! # 本 crate 与 `crates/agent-jvmti` / `crates/diagnostics` 的关系
//!
//! 同一台真 JVM、同一批事实，**零行代码共享**（`Cargo.toml` 里没有一个 `jpa-*` 依赖）。
//! 需要独立复测的具体命题只有一句：**「方法事件真的从目标进程流出来了」**。
//! 这句话若由产品自己的 `receiver.rs` 解码后断言，则以下四种故障在证据上不可区分：
//!
//! 1. agent 一个事件也没产；
//! 2. agent 产了但帧布局与核心侧不一致（偏移差一字节就全是零）；
//! 3. 核心侧解码正确但把有效帧判成了协议违例；
//! 4. 事件在暂存块里没交接出去（本轮真机实测命中的正是这一条，见下）。
//!
//! 因此 [`wire`] 里的魔数、类别码、字段偏移是**对着 §19.4 的帧表重新写一遍**的，
//! 不 `include!` 也不复用产品常量；[`agent`] 只用 JDK 自带的 `java` / `jcmd` 驱动目标。
//!
//! # 四臂
//!
//! | 臂 | 命题 | 判据 |
//! |---|---|---|
//! | E1 | 预装载 + `javac -g` 的类能产出 ENTER/EXIT 事件 | HELLO + ≥1 BATCH + 记录字段自洽（method_id 等于下发 id、同线程时刻单调、depth 与 ENTER/EXIT 配对） |
//! | E2 | 无 LineNumberTable 的类显式判 UNSUPPORTED，**不用别的数据冒充** | agent 自报 `unsupported=1 tracked=0`，核心侧收到 0 条记录 |
//! | E3 | 动态 attach 失败时目标 JVM 存活且给出原因 | `jcmd` 返回非零 + 目标继续跑到正常退出 |
//! | cost | 方法追踪的开销是多少（§17.6 不得无测量结果宣称适合生产） | 同一负载「无 agent / agent 无命中 / agent 命中」三跑的墙钟与峰值驻留 |
//!
//! # 为什么 E1 曾经拿不到事件（本轮实测的两条真缺陷）
//!
//! 1. **暂存块只在写满时交接**：`BLOCK_EVENTS = 256`，于是一个被调用不到 256 次的
//!    方法从头到尾一个 BATCH 也发不出——目标退出时那些记录还会被计入丢弃。
//!    `§15.4` 第 4 条「刷新剩余缓冲」要求的是有界延迟，不是等满块。
//! 2. **ClassLoad 事件发在类准备之前**：`GetClassMethods` 此时返回
//!    `JVMTI_ERROR_CLASS_NOT_PREPARED(22)`，探针永远停在 pending。
//!
//! 两条都在 `crates/agent-jvmti/src/jvmti_agent.c` 侧修（偏差 **D-206 / D-209**），
//! 修没修好由本 crate 判：E1 拿不到记录就是没修好。
//!
//! # 退出码（`JPA-07-009 §5.5`）
//!
//! - `0` —— 所跑臂全部实测且判据成立；
//! - `2` —— 环境不具备（无 JDK / 无 agent 产物 / 无 `jcmd`）⇒ **SKIPPED，不是 PASS**；
//! - `1` —— 跑成了但判据不成立（结论需人判读）。

pub mod agent;
pub mod arms;
pub mod jdk;
pub mod wire;

/// 环境不具备 ⇒ SKIPPED。
pub const EXIT_SKIPPED: i32 = 2;
/// 实测跑通且判据成立。
pub const EXIT_PASS: i32 = 0;
/// 跑成了但判据不成立。
pub const EXIT_FAIL: i32 = 1;
