//! POC-13 —— JVM 在线采集验证的**独立复测**面（`JPA-09-004 §16`，计划 §Stage 5 附带补验）。
//!
//! # 本 crate 与 `crates/collector-attach` 的关系
//!
//! 两者跑的是同一台真 JVM、断的是同一批事实，但**没有一行代码共享**（`Cargo.toml` 里
//! 一个 `jpa-*` 依赖都没有，与其余 poc-* 成员同口径 —— `JPA-09-005 §4.1`）。这不是重复
//! 劳动，而是本 PoC 的全部价值所在：
//!
//! 产品侧的结论是产品自己的解析器给出的。当结论是「`jcmd Thread.print` 不输出 ownable 段」
//! 时，有两种解释能产生完全相同的数据 —— ① JVM 真不输出，② 我们的解析器把段数成 0。
//! 只有换一套实现、换一套计数方式再数一遍，才能把 ① 与 ② 分开。本 crate 走的就是
//! 「只数段头行与 `- <0x` 行、不建任何结构体」这条路（见 [`thread_dump::count`]）。
//!
//! # 四臂（§16.2 的 1/4/5/8）
//!
//! | 臂 | 模块 | 独立证人 |
//! |---|---|---|
//! | Process Discovery | [`discovery`] | `ps` + `jps`，与产品的注入式 runner 无关 |
//! | Attach | [`attach`] | JDK 自带 `jcmd`，与产品的 `AttachBridge.java` 无关 |
//! | Thread Dump | [`thread_dump`] | 四组合原始计数，与产品的 `SectionCounts` 无关 |
//! | Capability Detection | [`capability`] | `jcmd help` + 真试一次，与产品的探针无关 |
//!
//! §16.2 的另外四项（JMX / Heap Dump / CPU Profiler）不在这里出标签：它们的权威结论
//! 已各有落点（`POC-13-实验报告.md §8.2`、Stage 6、O6 裁定不做），在此重复制定就是同一事实
//! 两处维护。[`capability::ARMS_16_2`] 仍列全八项，缺证据的行落 `NOT_DETECTED` + 指针。
//!
//! # 退出码（`JPA-07-009 §5.5`）
//!
//! - `0` —— 四臂全部实测；
//! - `2` —— 环境不具备（无 `POC13_JDK` / 无 JDK 工具 / 目标起不来）⇒ **SKIPPED，不是 PASS**；
//! - `1` —— 跑成了但结论自相矛盾（例如目标自报持锁而四组合一律拿不到段头）。
//!
//! 门禁侧把 2 计入 CONDITIONAL。把「本机没装 `jstack`」写成 0 是这一类脚本唯一真正的风险。

pub mod attach;
pub mod capability;
pub mod discovery;
pub mod jdk;
pub mod thread_dump;

/// 环境不具备 ⇒ SKIPPED（退出码 2 的语义名，别让调用方记数字）。
pub const EXIT_SKIPPED: i32 = 2;
/// 实测跑通且无矛盾。
pub const EXIT_PASS: i32 = 0;
/// 跑成了但结论需要人来判读。
pub const EXIT_FAIL: i32 = 1;
