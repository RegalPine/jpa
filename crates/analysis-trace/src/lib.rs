//! `jpa-analysis-trace` —— Trace 与异步上下文关联分析（JPA-04-009 Trace 关联分析
//! 规范 §4~§7；JPA-04-007 §13 线程↔Trace 关联；WP-P6-007/008/010/011/012）。
//!
//! ## 本 crate 当前的交付状态
//!
//! **Stage 5 已实装**：五个算法模块全部落地（WP-P6-007/008/010/011/012），入口依次是
//! [`tree::TraceTree::build`]、[`async_context::AsyncContextReport::build`]、
//! [`logical_call::LogicalCallReport::build`]、[`critical_path::CriticalPathReport::build`]、
//! [`jvm_link::JvmLinkReport::build`]。跨域一律**只以 domain 对象为参数**（P6 计划
//! §Stage 5 括号里的原话）：本层只吃 `domain::trace::Span` / `domain::thread::Thread` /
//! `domain::lock::LockEvent` / `domain::profile::Sample` / `domain::gc::GcEvent`，
//! **不依赖任何 `parser-*`**（架构守护的禁边）——所以测试侧自带仅测试读取器，端到端
//! 解码链路在 `parser-otel/tests/real_dump.rs` 对账。关联三元组复用
//! `domain::relation::{CorrelationMethod, CorrelationType, CorrelationMetadata}` +
//! `kernel::confidence::ConfidenceLevel`，**不建第二套**（`JPA-09-005 §5.2`、
//! P6 入口文档 **R-61**，由 `application/tests/architecture_guard.rs` 的
//! `the_correlation_confidence_vocabulary_has_exactly_one_owner` 实跑命中）。
//!
//! | WP | 主题 | 模块 | 状态 |
//! |---|---|---|---|
//! | WP-P6-007 | Executor / Future / CompletableFuture / ForkJoinPool 上下文关联 | `async_context.rs` | 已交付 |
//! | WP-P6-008 | 同步调用 / 异步提交 / 异步执行 / 回调四类逻辑调用关系 | `logical_call.rs` | 已交付 |
//! | WP-P6-010 | Trace Tree / Span Tree / Span Link + 完整性分区 | `tree.rs` | 已交付 |
//! | WP-P6-011 | 并行分支 / 时间重叠 / 异步链接的关键路径 | `critical_path.rs` | 已交付 |
//! | WP-P6-012 | Span ↔ 线程 / 方法 / Profile / GC / 锁 的证据关联 | `jvm_link.rs` | 已交付 |
//!
//! ## 验收入口
//!
//! - `tests/golden_trace.rs`（13 例）：GD-P25 的 §15.5 五通过条件**逐数字**对账
//!   （C1 `150/59/6/0/156`、C2 `242/242/0`、C3 `6/6/0`、C4 `114/108/6`、
//!   C5 `6/0/0/PARTIAL`）+ jstack/jcmd 侧 `49/48` 与 ownable `34/33 → 2 条`。
//! - `--lib` 的 48 例：四条护栏在**构造输入**上的语义（含预算拒绝、双代属性键）。
//!
//! ## 属性键的两代口径（会直接影响分区，不是细节）
//!
//! POC-12 自产导出器写的是 `jpa.thread` / `jpa.tid`，而 GD-P20 用的是官方语义约定
//! `thread.name` / `thread.id`。只认一代会把另一代的具名 Span 全读成 unlinked——
//! 那正是「ghost-thread 保持 unlinked」这条断言**看起来通过**的形态。因此线程键一律
//! 经 [`jvm_link::THREAD_NAME_KEYS`] / [`jvm_link::THREAD_ID_KEYS`] +
//! [`async_context::attribute_any`] 取值，与夹具清单器 `otlp-census.py` 的同名常量
//! 逐字同口径。
//!
//! ## 四条语义护栏（POC-12 已逐个给反例，本层复用同一批断言）
//!
//! 证据：`poc/reports/POC-12-实验报告.md` §15.4 / §15.5、
//! `tests/golden/trace/GD-P25-jdk21-otlp-json-spans.yaml`。
//!
//! 1. **线程池复用不得造成跨请求错误归属**。POC-12 特意做了「同一 worker 先后跑两个
//!    traceId」的负样本，六策略的误归属合计 **0**（S1 84/0/0、S2 97/0/83、S3 12/0/174、
//!    S4 115/0/3、S5 16/0/3、S6 18/0/0 —— 后两列是「正确/误归属/漏关联」）。
//!    按线程名或 tid 直接归 Trace 的实现会在这里翻红。
//! 2. **时间重叠 ≠ 调用关系**。`critical_path.rs` 里这条要做成机械可检（内联禁词 +
//!    用例黑盒双侧），不能只写在注释里——S2/S3 的「漏关联 83/174」正是**故意保留**的：
//!    宁可漏，也不靠重叠硬造边。
//! 3. **孤儿 parent 不伪造虚拟根、缺失 Span 不补齐**。GD-P25 实测 orphan_parent = **6**、
//!    root = **90**、无线程名 = **6**，`TraceCompleteness` 必须显式分区
//!    （GD-P20 的 `orphan_parent_span_count == 1` 沿用，不得被真件带崩）。
//! 4. **已观测关联与推断关联分区输出**，各自带依据与置信度；无法关联者保持
//!    `unlinked`（GD-P20 的 ghost-thread 负样本）。GD-P25 的 6 对悬空 parentId 已逐对
//!    落 golden（spanId→parentId 明文），Stage 5 的树构建必须报出同样的 6 条而不是
//!    「静默丢弃后只剩 174 条」。
//!
//! ## 本轮**没有**在这里做的事（不得被读成已做）
//!
//! - 报告三节与 CLI 子命令在 Stage 6 接线；本层只交付判定与 `summary_lines()`。
//! - golden 的 S4（JFR 锁事件归属 `115/354/3`）与 S5 多证据臂（`16/3`）要喂
//!   `jdk.*.txt` 的 JFR 文本事件与 `jstack -l` 的 ownable 条目；`JvmLinkInput` 已留
//!   `lock_events` / `samples` / `gc_events` 三个入口，但**本批夹具没有可用的文本
//!   读取器**，`golden_trace.rs` 只跑 OTLP 单源臂（锁维度 19 条一律降级），那两处的
//!   逐数对账仍留在 POC-12 报告，由 `jvm_link.rs` 的内联单测在构造输入上验语义。
//!
//! ## 与 `analysis-thread` / `analysis-lock` 的分工
//!
//! Span ↔ 线程 / 锁 的关联只在本 crate 做**证据引用**（谁在什么时间窗持有什么），
//! 等待图与环检测住在 `analysis-thread`；两者共享的是 `domain::WaitForGraph` 与
//! `domain::trace::*` 这些**数据**，不是 crate 间边。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

// Stage 5 逐模块实装（WP-P6-007/008/010/011/012）。刻意不留空 `pub mod`：
// 空模块会让架构守护的源码扫描在什么都没有的文件上恒真。
pub mod async_context;
pub mod critical_path;
pub mod jvm_link;
pub mod logical_call;
pub mod tree;
