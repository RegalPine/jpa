//! `jpa-collector-jmx` —— JMX 采集适配器（JPA-03-002 §15.3/§3.1/§4/§8；P7 计划 §Stage 1
//! 建档、§Stage 4 落地实现；WP-P7-003 JMX Adapter / WP-P7-005 JVM 实时指标 /
//! WP-P7-007 监控数据管理）。
//!
//! # 本 crate 当前的交付状态
//!
//! **Stage 4 已交付**：`mbeans` / `normalizer` / `metrics` / `sampling` / `bridge` /
//! `transport` / `adapter` 七个模块 + `java/com/jpa/bridge/JmxBridge.java` 两臂。交付的模块清单：
//!
//! | 模块 | 内容 | 规范锚点 |
//! |---|---|---|
//! | `mbeans.rs` | 九个标准 MBean 的 ObjectName 表（逐名写死，不靠推导） | `JPA-03-002 §3.1` |
//! | `bridge.rs` | 请求编排 + `JmxBridge.java` 的两臂（JDK 21 `jdk.attach` / JDK 8 `tools.jar`） | `JPA-03-002 §15.3` 十条职责 |
//! | `metrics.rs` | 五族统一指标目录：Heap / GC / Thread / ClassLoading / CPU + `§3.7` 按需面（状态计数、每线程 CPU） | 计划 §Stage 4、`JPA-02-012 §8` |
//! | `sampling.rs` | 固定间隔 + 抖动上限 + 背压丢点计数 + `RetentionPolicy` 三层 | `JPA-03-002 §8` |
//! | `normalizer.rs` | MBean 值 → `domain::metric::MetricPoint`（带 quality + provenance） | `JPA-02-012 §8.5` |
//! | `transport.rs` | `BridgeTransport` 的真进程实现（管道 / 超时 / 回收） | `JPA-03-002 §15.6` |
//! | `adapter.rs` | `Collector` trait 装配：`preflight → start → poll* → stop\|cancel` | `JPA-07-003 §4.4.1`、计划 §Stage 4 |
//!
//! # 三条不能靠「顺手写一下」绕过的事实（POC/实测，非推测）
//!
//! 1. **未采到的属性读 ABSENT，不读 0**（P6 既有纪律）。MBean 抛
//!    `AttributeNotFoundException` / `MBeanNotFoundException` 与「该值是 0」是两件
//!    不同的事，混成一件事会让 GC 次数为 0 与「拿不到 GC 计数」在报告里长得一样。
//! 2. **`getSystemLoadAverage` 在 macOS 有值、Windows 无值 ⇒ 读 UNKNOWN 不读 0**；
//!    且 `JVM_Cpu` 与 `HostCpu` **必须分列**——P6 已核实 `vm.loadavg`（JVM 自报）
//!    在容器与限频场景失真（P6 报告同族教训），一次混列会把整机负载算到进程头上。
//! 3. **Bridge 的职责严格限于 `JPA-03-002 §15.3` 的十条职责：不做分析、不落库、
//!    不推断。** 一旦 `JmxBridge.java` 里出现「算个平均值」，指标口径就从 JVM 事实
//!    变成二级推断，而 `MetricPoint.quality` 仍会被读成 OBSERVED。
//!    唯一的例外是 `read_thread_info`（入口文档 **D-137**）：计划要的「线程状态
//!    计数」与「每线程 CPU」在十条职责里**没有落点**——属性读不含接口方法调用。
//!    它是**一次接口调用的原样回传**而不是聚合，所以不违反上面那条纪律；也正因此
//!    它必须登记为偏差而不是当成「职责之一」。
//!
//! # 交付边界（本 Stage 不做的部分）
//!
//! 线程栈与锁信息不在本 Stage：`max_stack_depth` 默认 0，整份 `CompositeData` 会
//! 顶穿单帧上限（**D-141**）；完整的线程详情归 WP-P7-009 的 thread dump 双通道。
//! Notification 同理——本桥是请求-响应模型，无服务端推送通道，判
//! `UNAVAILABLE(DisabledByTarget)` 而不是「没测」（**D-139**）。
//! 真 JVM 两臂的手跑证据件是 `examples/live_smoke.rs`（落 crate 而非独立 poc
//! crate 的理由见 **D-148**），它不是库的一部分、也不进依赖图。
//!
//! # 依赖纪律
//!
//! 只允许 `jpa-collector-core` + `jpa-kernel` + `jpa-domain`；**不得直连
//! `jpa-collector-attach`**（兄弟互不可见，与 parser 族同构），local connector address
//! 由 application 组合根作为参数传入。JSON 走 `jpa_collector_core::json`。

// ───────────────────────────── Stage 4 模块 ─────────────────────────────

/// MBean 采集范围表（`JPA-03-002 §3.1` 九个标准 MBean + `§4` HotSpot 扩展）。
///
/// ObjectName 逐字写死、属性只作**候选**声明——这条分界的理由写在模块头。
pub mod mbeans;

/// 归一化：原始 MBean 值 → `domain::metric::MetricPoint`（`§6/§13/§14.3`）。
///
/// `§13.1` 的十字结果质量词表住在本模块，并对 `kernel::QualityState` 做**纯函数
/// 投影**；不在 domain 里另建第二套证据质量枚举的裁定见模块头。
pub mod normalizer;

/// 五族统一指标目录（`§7`）+ `§7.4` 的 Counter 差分六要素 + `§3.7` 线程状态计数。
///
/// 目录必须**建一次反复用**：`MetricId` 每现构一次就把序列击碎成单点，
/// 而所有单点断言仍然全绿——裁定见模块头。
pub mod metrics;

/// 采样调度（`§8`）：分组轮询 + 抖动上限 + 背压丢轮 + 四类超时 + 三层保留。
///
/// 间隔表不住在这里而是派生自 `metrics::MBeanKey`，两处各抄一份就会出现
/// 「调度跑 5 s、规则表声明 10 s」；理由见模块头。
pub mod sampling;

/// Bridge 请求编排（`JPA-03-002 §9.4/§15.3/§15.5/§15.6`）：连接状态机 + 两臂
/// 分派 + 单对象往返 + 失败/降级/超时披露。
///
/// `BridgeTransport` trait 存在的第一理由是 **CI 无 JDK 也必须全绿**：真进程
/// 监督归 `collector-core::bridge`，本模块只管「一行请求换一行响应」的编排。
pub mod bridge;

/// 真桥子进程的传输层：`BridgeTransport` 的 `std::process` 实现。
///
/// 与 `bridge.rs` 分开的理由是**可测面**：编排逻辑用闭包假桥跑完（CI 无 JDK 也全绿），
/// 而管道/超时/回收这些只有真进程才暴露的问题单独一组用例（用 `/bin/sh`，不用 java）。
pub mod transport;

/// `contract::Collector` 的 JMX 实现：把 `bridge`/`sampling`/`normalizer` 接成
/// `preflight → start → poll* → stop|cancel` 的装配层。
///
/// 传输工厂是注入的（`BridgeFactory`）而不是在 `start` 里直接 `Command::new("java")`：
/// 计划 §Test Plan 的 CLI 行要求「假 bridge，CI 无 JDK 也必须全绿」，而 §15.7 的
/// 两臂本来就需要按探测结果换不同的启动规格。
pub mod adapter;
