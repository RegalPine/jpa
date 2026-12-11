# JPA-04-009 Trace 关联分析规范

**文档编号**：JPA-04-009  
**文档名称**：Trace 关联分析规范  
**所属系列**：JPA-04 分析引擎  
**版本**：V1.0  
**状态**：初稿  
**技术基线**：Rust

**上游规范**：

- JPA-01-008《调用链分析业务规范》
- JPA-01-011《性能根因分析业务规范》
- JPA-01-013《Agent 智能诊断业务规范》
- JPA-02-003《CPU 与 Profile 本体规范》
- JPA-02-006《线程与锁本体规范》
- JPA-02-007《类与方法本体规范》
- JPA-02-008《Trace 与 Span 本体规范》
- JPA-02-010《性能诊断与证据本体规范》
- JPA-02-011《时间与关联语义规范》
- JPA-02-012《统一性能数据模型规范》
- JPA-03-003《JFR 采集规范》
- JPA-03-009《OpenTelemetry 集成规范》
- JPA-03-010《运行时探针与字节码增强规范》
- JPA-04-002《CPU Profile 分析规范》
- JPA-04-007《线程与锁分析规范》
- JPA-04-008《方法调用分析规范》

**下游规范**：

- JPA-04-011《性能异常检测规范》
- JPA-04-012《根因分析引擎规范》

---

## 1. 概述

### 1.1 建设背景

现代 Java 应用通常采用微服务、异步执行、线程池、消息队列和分布式数据库等架构。

一次业务请求可能跨越多个服务、进程、线程和执行任务。

分布式 Trace 能够描述请求经过的服务及 Span 关系，但通常无法完整解释 JVM 内部发生了什么。

例如：

- 某个 HTTP 请求为什么响应缓慢？
- 慢请求主要消耗在哪个服务？
- 某个 Span 对应的 Java 方法执行了哪些操作？
- 请求处理期间是否发生锁竞争？
- 请求延迟是否来自线程池排队？
- 某个服务的 CPU 消耗主要由哪些请求贡献？
- 某个 GC Pause 是否影响了请求响应时间？
- 异步任务是否正确延续了原始 Trace Context？
- 某个服务的 P99 延迟增长是否来自下游服务？

单独使用 Trace、CPU Profile、Thread Dump 或 JFR，无法完整回答上述问题。

因此，需要建立统一的 Trace 关联分析引擎。

### 1.2 建设目标

本规范定义：

1. Trace 与 Span 标准化。
2. Trace/Span 身份解析。
3. Span 时间区间建模。
4. Trace 树与 Span 图构建。
5. Span 与 JVM Instance 关联。
6. Span 与 Thread 关联。
7. Span 与 Task 关联。
8. Span 与 Java Method 关联。
9. Span 与 CPU Profile 关联。
10. Span 与线程锁事件关联。
11. Span 与 GC 事件关联。
12. Span 与 JVM 内部事件关联。
13. Span 与方法调用树关联。
14. 跨服务时间关联。
15. 异步上下文关联。
16. Trace 性能分解。
17. Trace 级热点分析。
18. Trace 差分分析。
19. 慢请求证据组织。
20. 跨域性能诊断数据输出。

### 1.3 核心原则

- Trace 是分布式请求观测模型。
- Span 是 Trace 中的一个执行或操作观测单元。
- Method Execution 是 JVM 内部的方法执行模型。
- Thread 是 JVM 执行资源模型。
- Task 是逻辑任务模型。
- CPU Profile 是统计采样模型。
- GC Event 是 JVM 垃圾回收事件模型。
- 不同模型不能强制合并为同一实体。
- Trace 与 Span 的关联必须保留来源。
- 时间重叠不等于调用关系。
- Span Duration 不等于 CPU Time。
- Span Duration 不等于方法执行时间。
- 一个 Span 可以包含多个方法执行。
- 一个方法执行也可能无法关联任何 Span。
- 关联失败必须允许存在，不得通过猜测强行补全。

---

## 2. 分析范围与边界

### 2.1 分析对象

| 对象 | 说明 |
|---|---|
| Trace | 分布式请求链 |
| Span | Trace 中的执行片段 |
| Span Event | Span 内部事件 |
| Span Link | Span 之间的关联 |
| Service | 服务实体 |
| Service Instance | 服务实例 |
| JVM Instance | JVM 实例 |
| Process | 操作系统进程 |
| Thread | JVM 线程 |
| Task | 逻辑执行任务 |
| Method Execution | 方法执行区间 |
| Profile Sample | Profile 采样观测 |
| Lock Event | 锁相关事件 |
| GC Event | 垃圾回收事件 |
| Runtime Event | JVM 运行时事件 |

### 2.2 本引擎负责

- Trace 数据标准化。
- Trace/Span 结构构建。
- Trace Context 解析。
- Span 与 JVM 运行实例关联。
- Span 与方法调用关联。
- Span 与 Profile 样本关联。
- Span 与线程、任务关联。
- Span 与 JVM 事件关联。
- 时间区间关联分析。
- Trace 性能分解。
- Trace 级热点分析。
- 跨域关联证据生成。

### 2.3 非目标

本引擎不负责：

- OpenTelemetry SDK 实现。
- Trace Collector 实现。
- 完整分布式追踪平台。
- 服务拓扑管理平台。
- 日志平台。
- APM 后端存储平台。
- 完整 CPU Profiler。
- 方法调用事件采集。
- GC 事件采集。
- 最终性能根因判定。

Trace 数据采集与传输由 JPA-03-009 负责。

方法调用事件与方法身份由 JPA-04-008 负责。

最终根因判定由 JPA-04-012 负责。

### 2.4 与通用 APM 的区别

本产品不是单纯的分布式 APM 平台。

其重点是将分布式请求上下文与 JVM 内部运行行为关联。

```mermaid
flowchart TD
    A["Distributed Trace"]
    B["Service / Span"]
    C["JVM Instance"]
    D["Thread / Task"]
    E["Java Method"]
    F["CPU Profile"]
    G["Lock / Thread Events"]
    H["GC / JVM Events"]
    I["Unified Performance Analysis"]

    A --> B
    B --> C
    C --> D
    D --> E
    E --> F
    E --> G
    C --> H
    B --> I
    E --> I
    F --> I
    G --> I
    H --> I
```

---

## 3. 总体架构

### 3.1 分析架构

```mermaid
flowchart TD
    A["OTLP / Trace / Span"]
    B["Trace Ingestion"]
    C["Trace Normalizer"]
    D["Trace Identity Resolver"]
    E["Trace Graph Builder"]
    F["Time Alignment Engine"]
    G["Runtime Identity Resolver"]
    H["Execution Context Resolver"]
    I["Method Correlator"]
    J["Profile Correlator"]
    K["Thread / Lock Correlator"]
    L["GC / JVM Event Correlator"]
    M["Cross-domain Correlation Graph"]
    N["Trace Performance Analyzer"]
    O["Finding / Evidence Generator"]

    A --> B
    B --> C
    C --> D
    D --> E
    C --> F
    F --> G
    G --> H
    H --> I
    H --> J
    H --> K
    G --> L
    E --> M
    I --> M
    J --> M
    K --> M
    L --> M
    M --> N
    N --> O
```

### 3.2 分析处理阶段

| 阶段 | 职责 |
|---|---|
| Trace Ingestion | 接收 Trace 数据 |
| Normalization | 统一 Trace/Span 模型 |
| Identity Resolution | 解析 Trace 和 Span 身份 |
| Graph Building | 构建 Trace 图 |
| Time Alignment | 统一时间语义 |
| Runtime Resolution | 定位 JVM 实例 |
| Context Resolution | 解析线程和任务 |
| Correlation | 跨域数据关联 |
| Aggregation | 聚合 Trace 性能数据 |
| Diagnosis Preparation | 生成证据和分析结果 |

---

## 4. Trace 与 Span 领域模型

### 4.1 Trace

Trace 表示一次具有统一 Trace Identity 的分布式执行观测。

```text
Trace
├── Trace ID
├── Root Span
├── Span Collection
├── Start Time
├── End Time
├── Duration
├── Service Collection
├── Trace State
├── Source
└── Quality
```

Trace ID 应遵循来源系统定义的格式和长度约束。

对于 OpenTelemetry，应使用其规定的 Trace ID 语义。

### 4.2 Span

Span 表示 Trace 中一个执行或操作观测单元。

```text
Span
├── Trace ID
├── Span ID
├── Parent Span ID
├── Span Name
├── Span Kind
├── Service Identity
├── Start Timestamp
├── End Timestamp
├── Duration
├── Status
├── Attributes
├── Events
├── Links
└── Source
```

### 4.3 Span Kind

支持：

- INTERNAL。
- SERVER。
- CLIENT。
- PRODUCER。
- CONSUMER。

应保留原始 Span Kind。

不能仅凭 Span 名称推断 Span 类型。

### 4.4 Span Status

支持：

- UNSET。
- OK。
- ERROR。

Span Status 与 HTTP 状态码、业务异常和 JVM 异常并不是同一语义。

### 4.5 Span Event

Span Event 用于表示 Span 生命周期内发生的事件。

例如：

- Exception。
- Message Received。
- Message Sent。
- Retry。
- Cache Miss。
- Custom Runtime Event。

必须保留事件时间、属性和来源。

### 4.6 Span Link

Span Link 表示两个 Span 之间存在关联，但不一定存在 Parent/Child 关系。

典型场景：

- 批处理任务关联多个上游 Trace。
- 消息消费关联消息生产 Span。
- Fan-in/Fan-out。
- 跨任务上下文关联。

不能把 Link 强行转换为父子关系。

---

## 5. Trace 图构建

### 5.1 Trace Graph

Trace Graph 表示 Trace 中 Span 之间的结构关系。

```text
TraceGraph
├── Trace Identity
├── Span Nodes
├── Parent Edges
├── Link Edges
├── Root Candidates
├── Orphan Spans
└── Quality Metadata
```

### 5.2 Parent/Child

如果 Span 存在有效 Parent Span ID，应建立 Parent/Child 关系。

必须验证：

- Parent 与 Child 的 Trace ID 一致。
- Parent Span Identity 唯一。
- Parent/Child 关系不存在非法自引用。
- 结构中不存在无法解释的父子循环。

### 5.3 Orphan Span

以下情况可能产生 Orphan Span：

- 父 Span 未采集。
- 上游数据被采样丢弃。
- Trace 数据不完整。
- 跨系统上下文丢失。
- 数据传输失败。

Orphan Span 不一定代表采集错误。

必须保留其原始身份和缺失原因。

### 5.4 多根 Trace

一个 Trace 数据集合可能由于采样或部分数据缺失而出现多个 Root Candidate。

不能为了形成单一树结构而随意添加虚构父节点。

可以在展示层使用 Synthetic Root，但必须标记为展示节点，不得作为原始 Span。

### 5.5 Span Link

Span Link 应作为独立边类型保存。

```text
TraceEdge
├── SOURCE_SPAN
├── TARGET_SPAN
├── EDGE_TYPE
├── LINK_ATTRIBUTES
└── SOURCE
```

### 5.6 Trace 结构质量

至少检查：

- Span ID 冲突。
- Parent Span 缺失。
- Trace ID 不一致。
- 非法父子关系。
- Span 时间异常。
- Span 重复。
- Link 目标缺失。
- 部分 Trace 丢失。

---

## 6. Trace 时间模型

### 6.1 时间字段

必须支持：

- Start Timestamp。
- End Timestamp。
- Duration。
- Event Timestamp。
- Observation Timestamp。
- Ingestion Timestamp。
- Clock Source。
- Clock Precision。

### 6.2 Span Duration

\[
Duration_{span}=EndTime-StartTime
\]

Duration 必须保留原始单位和精度。

### 6.3 时间基准

不同来源可能使用：

- Unix Epoch。
- Monotonic Clock。
- JVM Relative Time。
- Process Relative Time。
- Collector Receive Time。

不能直接比较不同时间基准的数值。

### 6.4 时钟偏差

跨主机 Trace 可能存在时钟偏差。

必须记录：

- Clock Offset Estimate。
- Clock Uncertainty。
- Clock Synchronization Source。
- Time Precision。

如果时钟偏差未知，跨主机精确耗时分解应标记为不可靠。

### 6.5 时间区间模型

所有时间区间采用统一内部表达：

```text
TimeInterval
├── Start
├── End
├── Time Domain
├── Clock Source
├── Precision
├── Uncertainty
└── Validity
```

### 6.6 时间重叠

两个事件时间重叠只能说明其观测区间存在交集。

不能直接推断：

- 两者存在调用关系。
- 一个事件导致另一个事件。
- 一个 Span 等待另一个 Span。
- 某个 GC Event 必然影响某个请求。

---

## 7. Trace 与 JVM 实例关联

### 7.1 关联目标

将 Span 所属服务实例映射到具体 JVM Instance。

### 7.2 关联字段

优先使用：

- Service Name。
- Service Namespace。
- Service Instance ID。
- Deployment Environment。
- Host Identity。
- Container ID。
- Process ID。
- JVM Instance ID。

### 7.3 JVM Instance Identity

JVM Instance 必须代表一次具体 JVM 生命周期。

不能只使用 PID 作为身份。

应结合：

- Process Start Time。
- JVM Start Time。
- Host Identity。
- Container Identity。
- JVM Runtime Identity。

### 7.4 关联方式

支持：

1. 明确 JVM Instance ID。
2. 明确 Service Instance ID。
3. Process ID 与进程生命周期关联。
4. Container Identity 与进程关联。
5. Host、Process、时间窗口联合匹配。

### 7.5 关联等级

| 等级 | 说明 |
|---|---|
| EXACT | 明确 JVM Instance 标识 |
| STRONG | 明确 Service Instance 和进程身份 |
| HIGH | 多个环境字段一致 |
| MEDIUM | 环境和时间窗口联合匹配 |
| LOW | 仅部分字段匹配 |
| UNKNOWN | 无法确认 |

### 7.6 错误关联防护

必须防止：

- PID 复用。
- Container 重建。
- Service Instance ID 变化。
- 多 JVM 共用同一宿主机。
- 多个应用进程使用相同服务名。
- JVM 重启前后数据混合。

无法确认时应输出 UNKNOWN。

---

## 8. Span 与线程关联

### 8.1 关联目标

确定 Span 执行期间涉及哪些 JVM 线程。

### 8.2 Thread Context

```text
ThreadExecutionContext
├── JVM Instance
├── Thread Identity
├── Thread Name
├── Thread Type
├── Task Identity
├── Execution Interval
├── Mount/Unmount History
└── Source
```

### 8.3 关联证据

优先使用：

1. 方法执行事件中明确的 Thread Identity。
2. 探针事件中的 Span Context 与 Thread Identity。
3. JFR 中可关联的线程和执行事件。
4. 显式 Task Context。
5. 线程时间区间和执行上下文联合匹配。

### 8.4 线程模型

必须支持：

- Platform Thread。
- Virtual Thread。
- Carrier Thread。
- JVM Internal Thread。

### 8.5 虚拟线程

虚拟线程可能在执行过程中挂载到不同 Carrier Thread。

因此：

- Span 与 Virtual Thread 的关联应保持逻辑身份。
- Carrier Thread 关联作为物理执行上下文。
- Carrier Thread 变化不能自动切断 Span 与 Virtual Thread 的关联。
- 不得将 Carrier Thread 的全部 CPU 时间归属于某个虚拟线程。

### 8.6 多线程 Span

一个 Span 可能包含多个线程上的执行活动。

例如：

- 异步任务。
- ForkJoinPool。
- CompletableFuture。
- Reactive Pipeline。

必须支持一个 Span 关联多个 Thread Execution Context。

---

## 9. Span 与 Task 关联

### 9.1 Task Identity

Task 表示一个逻辑执行任务。

它与 Thread 不同。

一个 Task 可以：

- 在不同线程上执行。
- 被多个线程接力执行。
- 等待队列调度。
- 被拆分成子任务。
- 产生多个异步 Continuation。

### 9.2 Task 关联模型

```text
SpanTaskRelation
├── Trace ID
├── Span ID
├── Task ID
├── Parent Task ID
├── Executor Identity
├── Submission Time
├── Execution Start
├── Execution End
├── Completion Time
└── Correlation Confidence
```

### 9.3 队列等待

当能够观测任务提交与开始执行时：

\[
QueueWaitTime=ExecutionStart-SubmissionTime
\]

必须区分：

- Task Queue Wait。
- Thread Scheduling Wait。
- Lock Wait。
- Method Execution Time。

### 9.4 Task 与 Span 的关系

支持：

- Span 创建 Task。
- Span 等待 Task。
- Task 执行 Span 内部工作。
- Task 产生 Child Span。
- Task 关联 Continuation。

不能将所有 Task 都强制映射为 Span。

---

## 10. Span 与 Java 方法关联

### 10.1 关联目标

建立分布式操作与 JVM 内部方法执行之间的关联。

### 10.2 关联模型

```text
SpanMethodRelation
├── Trace ID
├── Span ID
├── JVM Instance ID
├── Method Identity
├── Method Execution ID
├── Thread Identity
├── Task Identity
├── Execution Interval
├── Relation Type
├── Evidence Source
└── Confidence
```

### 10.3 关联方式

支持：

- 显式 Trace Context 注入方法探针。
- Span Context 与 Method Event 关联。
- Thread/Task 上下文传播。
- JFR 自定义事件。
- Profile Session 时间区间关联。
- 方法执行区间与 Span 区间匹配。

### 10.4 关联优先级

推荐优先级：

1. 明确 Span ID 与 Method Execution 关联。
2. 明确 Trace Context 与 Method Execution 关联。
3. 明确 Task ID 关联。
4. Thread Identity + 时间区间 + 执行上下文。
5. 单纯时间区间重叠。

第 5 种只能作为弱关联候选。

### 10.5 一个 Span 对应多个方法

典型情况：

```mermaid
flowchart TD
    A["SERVER Span"]
    B["Controller.handle"]
    C["Service.execute"]
    D["Repository.find"]
    E["DatabaseClient.query"]

    A --> B
    B --> C
    C --> D
    D --> E
```

Span 不是单一方法的别名。

它可能覆盖大量方法调用。

### 10.6 一个方法对应多个 Span

一个通用方法可能被多个请求调用。

例如：

- HTTP 请求处理器。
- 数据库访问框架。
- JSON 序列化方法。
- 通用缓存方法。

必须通过执行上下文和时间区间区分具体执行实例。

不能只按 Method Identity 将其归入某一个 Span。

### 10.7 方法调用树关联

通过 JPA-04-008 的 Call Tree 获取方法执行层级。

建立：

```text
Span
  └── Method Execution Group
       └── Method Call Tree
```

该结构是跨模型关联视图，不代表 Span 与方法调用树之间存在严格一对一关系。

---

## 11. Span 与 CPU Profile 关联

### 11.1 分析目标

回答：

- 哪些请求消耗了最多 CPU？
- 某个慢请求的 CPU 消耗来自哪些方法？
- 某个服务 CPU 热点是否由少数请求贡献？
- CPU 高峰期间哪些 Span 正在执行？

### 11.2 Profile Sample 关联模型

```text
SpanProfileRelation
├── Trace ID
├── Span ID
├── Profile Session ID
├── Sample ID
├── Thread Identity
├── Sample Timestamp
├── Stack Trace
├── Weight
├── Relation Method
└── Confidence
```

### 11.3 关联条件

需要考虑：

- JVM Instance 一致。
- Thread Identity 一致。
- 时间基准兼容。
- Span 活跃时间区间。
- Profile Sample 时间戳。
- Trace Context 可用性。
- 异步任务关联。

### 11.4 Sample 归属

如果某个 CPU Sample 满足：

- 属于目标 JVM。
- 线程身份一致。
- 时间戳位于 Span 有效执行区间。
- 没有相互冲突的上下文证据。

可以将其关联为该 Span 的 CPU Sample Candidate。

如果同一线程上存在多个重叠 Span，则必须避免简单重复归属。

### 11.5 CPU 贡献统计

支持：

- Span CPU Weight。
- Span CPU Sample Count。
- Span Method CPU Weight。
- Service CPU Weight。
- Trace CPU Weight。

如果一个 Sample 无法唯一归属 Span，应保留为 Unattributed Sample。

### 11.6 统计限制

CPU Profile 的 Sample Weight 是统计估计。

因此：

- Trace CPU Time 可能是估算值。
- 方法 CPU Time 可能是估算值。
- 不应宣称其等于精确 CPU 执行时间。
- Profile 采样周期和采样策略必须保留。

### 11.7 Wall-clock Profile

Wall-clock Profile 可能包含：

- CPU 执行。
- 阻塞。
- 锁等待。
- 调度等待。

不能把 Wall-clock Sample Weight 直接当成 CPU 消耗。

---

## 12. Span 与线程锁事件关联

### 12.1 分析目标

识别请求执行期间的线程等待和锁竞争。

### 12.2 关联对象

- Thread State。
- Monitor Enter。
- Monitor Wait。
- Park。
- AQS。
- Explicit Lock。
- Lock Contention。
- Deadlock Candidate。

### 12.3 关联模型

```text
SpanLockRelation
├── Trace ID
├── Span ID
├── Thread Identity
├── Lock Identity
├── Lock Event
├── Wait Start
├── Wait End
├── Wait Duration
├── Method Context
└── Confidence
```

### 12.4 锁等待归属

当锁等待事件发生在 Span 关联线程的有效执行上下文中，可以建立候选关联。

如果同一线程同时具有多个活动上下文，必须保留归属不确定性。

### 12.5 线程池等待

需要区分：

- 任务提交前的等待。
- 任务队列等待。
- 线程池 Worker 不可用。
- Java Monitor 等待。
- 显式锁等待。
- 操作系统调度等待。

这些情况不能统称为 Lock Wait。

---

## 13. Span 与 GC 事件关联

### 13.1 分析目标

识别 GC 活动与请求延迟之间可能存在的关系。

### 13.2 关联对象

- GC Cycle。
- GC Phase。
- GC Pause。
- Safepoint。
- Allocation Pressure。
- Concurrent GC Activity。

### 13.3 时间关联

当 GC Pause 与 Span 执行时间区间重叠时，可以建立：

```text
SpanGCOverlap
├── Span ID
├── GC Event ID
├── Overlap Duration
├── Pause Duration
├── JVM Instance
└── Time Confidence
```

### 13.4 关联规则

必须区分：

- GC Pause 时间重叠。
- GC 对应用线程的实际暂停影响。
- Concurrent GC 对 CPU 的竞争影响。
- GC 期间发生的对象分配。
- GC 之后的请求延迟变化。

### 13.5 GC 影响分析

不能将完整 GC Pause Duration 直接累加到每个重叠 Span。

如果多个请求同时受同一次 Stop-the-World Pause 影响，重复累加会夸大整体影响。

需要提供：

- Global Pause Interval。
- Span Overlap Interval。
- Unique GC Pause Duration。
- Per-Span Estimated Impact。

Estimated Impact 必须明确是估算，不是精确业务损失。

### 13.6 并发 GC

Concurrent GC 与应用线程可能同时运行。

时间重叠本身不能证明某个请求受到明显影响。

应结合：

- CPU Usage。
- GC Thread CPU。
- Application Thread CPU。
- Allocation Rate。
- Request Latency。
- GC Phase。

---

## 14. Span 与 JVM 内部事件关联

### 14.1 事件范围

支持：

- Class Loading。
- Class Unloading。
- JIT Compilation。
- Deoptimization。
- Safepoint。
- VM Operation。
- Code Cache Events。
- JVM Internal Thread Activity。

### 14.2 分析目标

例如：

- 请求执行期间是否发生大量类加载？
- 请求延迟增长是否伴随 Deoptimization？
- 某个 Safepoint 是否影响请求执行？
- JIT 编译是否导致 CPU 突增？
- Code Cache 压力是否影响运行行为？

### 14.3 关联原则

必须保留：

- JVM Instance。
- Event Timestamp。
- Event Duration。
- Thread Identity。
- Event Type。
- Source。
- Correlation Confidence。

JVM 内部事件与 Span 的时间重叠不自动证明因果关系。

---

## 15. 跨服务 Trace 分析

### 15.1 服务调用关系

Trace Graph 可用于重建跨服务调用结构。

```mermaid
flowchart TD
    A["Gateway"]
    B["Order Service"]
    C["Inventory Service"]
    D["Payment Service"]
    E["Database"]

    A --> B
    B --> C
    B --> D
    C --> E
    D --> E
```

### 15.2 服务指标

支持：

- Request Count。
- Error Count。
- Error Rate。
- Average Latency。
- P50。
- P90。
- P95。
- P99。
- Max Latency。
- Throughput。

### 15.3 服务实例指标

支持：

- JVM CPU。
- JVM Heap。
- GC Pause。
- Thread Count。
- Thread Pool Queue。
- Lock Contention。
- Method Hotspots。

### 15.4 服务依赖性能

分析：

- 上游 Span 延迟。
- 下游 Span 延迟。
- 服务内部处理时间。
- Client Span。
- Server Span。
- 网络和传输等待候选。
- 异步消息等待。

### 15.5 延迟分解

对于有明确 Parent/Child 和时间边界的同步调用，可以分析：

- Parent Span Duration。
- Child Span Duration。
- Child Span Overlap。
- Uncovered Interval。

但不能简单执行：

\[
ParentDuration-\sum ChildDuration
\]

并将结果直接称为纯业务代码执行时间。

原因包括：

- Child Span 可能并行。
- Span 时间可能重叠。
- 子 Span 可能不完整。
- 异步任务可能跨越父 Span 生命周期。
- 上下游时钟可能存在偏差。
- 采样可能丢失部分 Span。

### 15.6 服务拓扑与 JVM 拓扑

必须区分：

- Service Topology。
- Service Instance Topology。
- JVM Runtime Topology。
- Method Call Topology。

这些拓扑之间通过明确关联关系连接，而不是合并成单一图结构。

---

## 16. Trace 性能分解

### 16.1 Trace Performance Profile

建议输出：

```text
TracePerformanceProfile
├── Trace Identity
├── Root Span
├── Service Breakdown
├── Span Breakdown
├── Method Breakdown
├── CPU Breakdown
├── Thread Breakdown
├── Lock Breakdown
├── GC Breakdown
├── JVM Event Breakdown
└── Quality Metadata
```

### 16.2 分析维度

- 请求总延迟。
- 服务耗时。
- Span 耗时。
- 方法 CPU 权重。
- 方法 Wall-clock 权重。
- 线程等待。
- 任务排队。
- 锁等待。
- GC Pause 重叠。
- JVM 内部事件。

### 16.3 时间占比

当各区间互不重叠且时间基准一致时，可以计算时间占比。

对于存在重叠的区间，应分别计算：

- Raw Duration Sum。
- Union Duration。
- Overlap Duration。

避免将并行执行时间重复计入总延迟。

### 16.4 Unattributed Time

无法解释的时间区间应保留为 Unattributed Time。

不能为了使性能分解结果达到 100%，而将未知时间强行归属某个方法或服务。

### 16.5 证据完整度

每个 Trace Performance Profile 必须输出：

- Trace Completeness。
- Span Coverage。
- JVM Association Coverage。
- Method Association Coverage。
- Profile Coverage。
- Thread Association Coverage。
- Time Alignment Quality。

---

## 17. Trace 热点分析

### 17.1 热点分类

- Slow Trace。
- Slow Span。
- Slow Service。
- CPU Heavy Trace。
- Lock Heavy Trace。
- GC Overlap Trace。
- High Allocation Trace。
- High Error Trace。
- High Queue Wait Trace。

### 17.2 慢请求分析

慢请求应结合：

- Trace Duration。
- Span Duration。
- Service Breakdown。
- Method Breakdown。
- CPU Profile。
- Lock Events。
- GC Events。
- Task Queue Wait。

### 17.3 请求热点

支持识别：

- 高 CPU 请求。
- 高 Wall-clock 请求。
- 高频调用请求。
- 高对象分配请求。
- 高锁等待请求。
- 下游依赖缓慢请求。

### 17.4 聚合热点

支持按：

- Service。
- Endpoint。
- Operation。
- Span Name。
- JVM Instance。
- Method。
- Time Window。
- Error Type。

聚合分析。

### 17.5 采样偏差

Trace Sampling 可能造成请求集合不完整。

必须明确：

- Head Sampling。
- Tail Sampling。
- Sampling Probability。
- Sampling Decision。
- Dropped Trace。
- Partial Trace。

如果无法确认采样概率，不应将样本统计直接解释为全量请求总体分布。

---

## 18. Trace 差分分析

### 18.1 比较对象

支持：

- Trace 与 Trace。
- Trace Group 与 Trace Group。
- 基线时间窗口与当前窗口。
- 应用版本 A 与版本 B。
- 服务实例之间的性能比较。

### 18.2 差分指标

- Trace Duration。
- Span Duration。
- Service Latency。
- CPU Weight。
- Method Hotspot。
- Lock Wait。
- GC Overlap。
- Error Rate。
- Queue Wait。

### 18.3 可比性

必须检查：

- Trace 采样策略。
- 请求类型。
- Endpoint。
- 工作负载。
- 服务版本。
- JVM 版本。
- 运行环境。
- Profile 策略。
- 线程池配置。
- Trace Completeness。

### 18.4 差分结果

输出：

- New Slow Span。
- Slowdown Service。
- CPU Hotspot Change。
- Lock Contention Change。
- GC Correlation Change。
- Method Call Path Change。
- Trace Structure Change。

### 18.5 解释限制

性能差分只能证明观测指标变化。

不能仅凭差分结果断定某次代码提交、某个方法或某次 GC 是唯一根因。

---

## 19. 关联算法与置信度

### 19.1 关联策略

采用多证据关联，不采用单一时间窗口匹配作为默认策略。

关联证据分为：

| 证据 | 说明 |
|---|---|
| Explicit Context | 显式上下文传播 |
| Identity Match | 身份匹配 |
| Thread Match | 线程匹配 |
| Task Match | 任务匹配 |
| Time Overlap | 时间区间重叠 |
| Stack Match | 调用栈匹配 |
| Service Match | 服务身份匹配 |
| Runtime Match | JVM 实例匹配 |

### 19.2 关联结果

```text
CorrelationResult
├── Source Entity
├── Target Entity
├── Relation Type
├── Evidence Collection
├── Confidence
├── Time Uncertainty
├── Source Provenance
├── Decision
└── Rejection Reason
```

### 19.3 关联状态

- CONFIRMED。
- HIGH_CONFIDENCE。
- CANDIDATE。
- AMBIGUOUS。
- REJECTED。
- UNKNOWN。

### 19.4 关联置信度

置信度必须由实际证据决定。

可以采用规则化评估，不建议初期采用没有可解释依据的黑盒加权分数。

### 19.5 冲突处理

如果出现：

- Thread Identity 冲突。
- JVM Instance 冲突。
- Trace Context 冲突。
- 时间区间不可能。
- Task Identity 冲突。

应降低置信度或拒绝关联。

### 19.6 关联解释

每个关联结果必须能够解释：

- 为什么建立关联。
- 使用了哪些证据。
- 哪些证据缺失。
- 是否存在冲突。
- 时间精度如何。
- 是否可能存在其他归属。

---

## 20. 数据质量与异常处理

### 20.1 Trace 数据问题

支持识别：

- Missing Span。
- Missing Parent。
- Duplicate Span。
- Invalid Timestamp。
- Invalid Duration。
- Incomplete Trace。
- Invalid Link。
- Context Propagation Failure。

### 20.2 JVM 数据问题

支持识别：

- JVM Identity Unknown。
- Thread Identity Unknown。
- Method Identity Unknown。
- Profile Data Missing。
- JFR Event Loss。
- Probe Event Loss。
- Runtime Clock Mismatch。

### 20.3 关联问题

支持识别：

- Ambiguous Span Association。
- Ambiguous Method Association。
- Thread Context Conflict。
- Task Context Conflict。
- Time Alignment Failure。
- Cross-host Clock Skew。
- Partial Trace Correlation。

### 20.4 数据质量等级

建议：

- COMPLETE。
- HIGH。
- PARTIAL。
- LOW。
- INVALID。

质量等级必须附带具体缺失项，不能只输出一个总体等级。

---

## 21. 统一数据模型

### 21.1 核心实体

| 实体 | 说明 |
|---|---|
| TraceIdentity | Trace 身份 |
| SpanIdentity | Span 身份 |
| TraceGraph | Trace 图 |
| TraceEdge | Trace 关系边 |
| SpanEvent | Span 事件 |
| SpanLink | Span 关联 |
| TraceRuntimeRelation | Trace 与 JVM 关联 |
| SpanThreadRelation | Span 与线程关联 |
| SpanTaskRelation | Span 与任务关联 |
| SpanMethodRelation | Span 与方法关联 |
| SpanProfileRelation | Span 与 Profile 关联 |
| SpanLockRelation | Span 与锁事件关联 |
| SpanGCRelation | Span 与 GC 事件关联 |
| TracePerformanceProfile | Trace 性能分解 |
| CorrelationResult | 关联结果 |

### 21.2 关联图

```mermaid
erDiagram
    TRACE ||--o{ SPAN : contains
    SPAN ||--o{ SPAN_EVENT : contains
    SPAN ||--o{ SPAN_LINK : references
    SPAN ||--o{ TRACE_RUNTIME_RELATION : associates
    SPAN ||--o{ SPAN_THREAD_RELATION : executes_on
    SPAN ||--o{ SPAN_TASK_RELATION : executes
    SPAN ||--o{ SPAN_METHOD_RELATION : contains
    SPAN ||--o{ SPAN_PROFILE_RELATION : correlates
    SPAN ||--o{ SPAN_LOCK_RELATION : overlaps
    SPAN ||--o{ SPAN_GC_RELATION : correlates
    JVM_INSTANCE ||--o{ SPAN : hosts
    METHOD_IDENTITY ||--o{ SPAN_METHOD_RELATION : identifies
    THREAD_ENTITY ||--o{ SPAN_THREAD_RELATION : participates
    TASK ||--o{ SPAN_TASK_RELATION : participates
```

### 21.3 关系语义

必须明确：

- Trace 包含 Span。
- Span 可以链接其他 Span。
- Span 可以关联 JVM Instance。
- Span 可以关联多个线程。
- Span 可以关联多个 Task。
- Span 可以包含多个方法执行。
- Span 可以关联多个 Profile Sample。
- Span 可以与多个 GC Event 时间重叠。

以上关系均不自动意味着因果关系。

### 21.4 数据溯源

每条关联边必须包含：

- Source Data ID。
- Source System。
- Collection Session。
- Correlation Rule Version。
- Evidence Set。
- Confidence。
- Created At。

---

## 22. 存储设计

### 22.1 Trace 元数据

```sql
CREATE TABLE trace_identity (
    id TEXT PRIMARY KEY,
    trace_id TEXT NOT NULL,
    source_id TEXT NOT NULL,
    start_time TEXT,
    end_time TEXT,
    completeness TEXT,
    UNIQUE(trace_id, source_id)
);
```

### 22.2 Span 元数据

```sql
CREATE TABLE span_identity (
    id TEXT PRIMARY KEY,
    trace_identity_id TEXT NOT NULL,
    span_id TEXT NOT NULL,
    parent_span_id TEXT,
    span_name TEXT NOT NULL,
    span_kind TEXT,
    start_time TEXT NOT NULL,
    end_time TEXT,
    status TEXT,
    service_instance_id TEXT,
    UNIQUE(trace_identity_id, span_id)
);
```

### 22.3 Span 与方法关联

```sql
CREATE TABLE span_method_relation (
    id TEXT PRIMARY KEY,
    span_identity_id TEXT NOT NULL,
    method_execution_id TEXT NOT NULL,
    method_identity_id TEXT,
    thread_id TEXT,
    task_id TEXT,
    relation_type TEXT NOT NULL,
    confidence REAL,
    evidence_ref TEXT NOT NULL
);
```

### 22.4 Span 与运行实例关联

```sql
CREATE TABLE span_runtime_relation (
    id TEXT PRIMARY KEY,
    span_identity_id TEXT NOT NULL,
    jvm_instance_id TEXT,
    relation_level TEXT NOT NULL,
    evidence_ref TEXT NOT NULL,
    confidence REAL
);
```

### 22.5 关联边存储

```sql
CREATE TABLE correlation_edge (
    id TEXT PRIMARY KEY,
    source_entity_type TEXT NOT NULL,
    source_entity_id TEXT NOT NULL,
    target_entity_type TEXT NOT NULL,
    target_entity_id TEXT NOT NULL,
    relation_type TEXT NOT NULL,
    confidence REAL,
    evidence_ref TEXT NOT NULL,
    rule_version TEXT NOT NULL
);
```

### 22.6 存储原则

SQLite 负责：

- Trace/Span 元数据。
- Trace Graph 索引。
- JVM 关联。
- 方法关联。
- 关联边。
- 性能分解结果。
- 诊断发现。

大型 Trace 原始数据和 Profile 数据采用文件或列式存储。

高频关联查询应使用复合索引。

---

## 23. Rust 模块设计

### 23.1 模块结构

```text
trace-correlation/
├── trace-model/
│   ├── trace.rs
│   ├── span.rs
│   ├── span_event.rs
│   ├── span_link.rs
│   └── trace_graph.rs
├── trace-normalizer/
│   ├── normalizer.rs
│   └── otel_mapper.rs
├── trace-identity/
│   ├── trace_resolver.rs
│   └── span_resolver.rs
├── trace-graph-engine/
│   ├── graph_builder.rs
│   ├── parent_resolver.rs
│   └── link_resolver.rs
├── time-alignment/
│   ├── clock_model.rs
│   ├── interval.rs
│   └── time_alignment.rs
├── runtime-correlation/
│   ├── jvm_resolver.rs
│   ├── process_resolver.rs
│   └── service_instance.rs
├── execution-context/
│   ├── thread_resolver.rs
│   ├── task_resolver.rs
│   └── context_propagation.rs
├── method-correlation/
│   ├── method_correlator.rs
│   └── call_tree_linker.rs
├── profile-correlation/
│   ├── sample_correlator.rs
│   └── profile_aggregator.rs
├── runtime-event-correlation/
│   ├── lock_correlator.rs
│   ├── gc_correlator.rs
│   └── jvm_event_correlator.rs
├── trace-performance/
│   ├── latency_breakdown.rs
│   ├── cpu_breakdown.rs
│   ├── service_breakdown.rs
│   └── trace_hotspot.rs
├── trace-diff/
│   ├── baseline.rs
│   └── diff_engine.rs
├── correlation-quality/
│   ├── confidence.rs
│   ├── evidence.rs
│   └── validator.rs
└── trace-api/
    ├── trace_query.rs
    ├── correlation_api.rs
    └── performance_api.rs
```

### 23.2 核心 Trait

```rust
pub trait TraceGraphBuilder {
    fn build(
        &self,
        spans: &[NormalizedSpan],
    ) -> Result<TraceGraph, TraceError>;
}

pub trait RuntimeInstanceResolver {
    fn resolve(
        &self,
        span: &NormalizedSpan,
    ) -> Result<RuntimeCorrelationResult, TraceError>;
}

pub trait SpanMethodCorrelator {
    fn correlate(
        &self,
        span: &Span,
        executions: &[MethodExecution],
    ) -> Result<Vec<CorrelationResult>, TraceError>;
}

pub trait ProfileSpanCorrelator {
    fn correlate(
        &self,
        span: &Span,
        samples: &[ProfileSample],
    ) -> Result<Vec<ProfileCorrelationResult>, TraceError>;
}

pub trait TracePerformanceAnalyzer {
    fn analyze(
        &self,
        trace: &TraceGraph,
        context: &TraceAnalysisContext,
    ) -> Result<TracePerformanceProfile, TraceError>;
}
```

### 23.3 并发策略

支持：

- 按 Trace ID 分区。
- 按 JVM Instance 分区。
- 按时间窗口分区。
- Span 图增量构建。
- Profile Sample 批量关联。
- 方法调用批量关联。
- 跨服务数据分布式归并。

必须避免跨 JVM Instance 错误合并同名线程和方法。

---

## 24. 对外接口

### 24.1 Trace 查询

```text
GET /api/v1/traces
GET /api/v1/traces/{traceId}
GET /api/v1/traces/{traceId}/spans
GET /api/v1/traces/{traceId}/graph
GET /api/v1/traces/{traceId}/performance
```

### 24.2 Span 查询

```text
GET /api/v1/spans/{spanId}
GET /api/v1/spans/{spanId}/methods
GET /api/v1/spans/{spanId}/threads
GET /api/v1/spans/{spanId}/tasks
GET /api/v1/spans/{spanId}/profiles
GET /api/v1/spans/{spanId}/locks
GET /api/v1/spans/{spanId}/gc-events
```

### 24.3 关联查询

```text
GET /api/v1/correlations
GET /api/v1/correlations/{correlationId}
GET /api/v1/correlations/by-trace/{traceId}
GET /api/v1/correlations/by-jvm/{jvmInstanceId}
GET /api/v1/correlations/by-method/{methodId}
```

### 24.4 性能分析

```text
POST /api/v1/trace-analysis
GET /api/v1/trace-analysis/{taskId}
GET /api/v1/trace-analysis/{taskId}/breakdown
GET /api/v1/trace-analysis/{taskId}/hotspots
GET /api/v1/trace-analysis/{taskId}/findings
GET /api/v1/trace-analysis/{taskId}/report
```

### 24.5 查询参数

支持：

- Trace ID。
- Span ID。
- Service。
- Service Instance。
- JVM Instance。
- Method Identity。
- Thread Identity。
- Task Identity。
- Time Window。
- Relation Type。
- Confidence Level。
- Data Quality。

---

## 25. 可视化规范

### 25.1 Trace Timeline

展示：

- Trace 总时间。
- Span 时间区间。
- Parent/Child 关系。
- Span Link。
- 服务边界。
- 异步任务。
- 时间不确定性。

### 25.2 Span Runtime View

在 Span 详情中展示：

- JVM Instance。
- 线程。
- Task。
- 方法调用树。
- CPU Profile。
- 锁事件。
- GC 事件。
- JVM 内部事件。

### 25.3 Trace Performance Breakdown

展示：

- Service Duration。
- Span Duration。
- Method CPU。
- Method Wall-clock。
- Queue Wait。
- Lock Wait。
- GC Overlap。
- Unattributed Time。

各项必须标记：

- 精确值。
- 估算值。
- 采样值。
- 未知值。

### 25.4 Cross-domain Timeline

将 Trace 与 JVM 事件放在统一时间轴上展示。

时间轴必须明确时钟来源和误差范围。

### 25.5 Correlation Graph

展示：

- Trace。
- Span。
- JVM。
- Thread。
- Task。
- Method。
- Profile Sample。
- GC Event。
- Lock Event。

不同实体采用不同节点类型，不得混淆其领域语义。

### 25.6 慢请求诊断视图

建议流程：

1. 选择慢请求。
2. 展开 Span 树。
3. 定位慢 Span。
4. 查看所属 JVM。
5. 查看关联线程和任务。
6. 查看方法调用树。
7. 查看 CPU Profile。
8. 查看锁等待与 GC 事件。
9. 查看关联证据。
10. 形成诊断假设。

---

## 26. 安全与资源控制

### 26.1 数据安全

Trace 属性可能包含：

- 用户标识。
- 请求参数。
- URL。
- 业务数据。
- 数据库语句。
- Token 或其他敏感字段。

必须支持：

- 敏感属性过滤。
- 属性脱敏。
- 数据访问权限。
- Trace 导出审计。
- 原始数据保留策略。

默认不得将敏感业务参数注入方法探针事件。

### 26.2 资源控制

限制：

- 单 Trace Span 数量。
- 单 Trace Link 数量。
- Trace 图深度。
- 关联候选数量。
- 单次关联查询时间。
- Profile Sample 数量。
- 时间窗口范围。
- 关联图节点和边数量。

### 26.3 大规模数据

支持：

- Trace 分区。
- Span 增量写入。
- 关联结果缓存。
- 按需展开方法调用树。
- 延迟加载 Profile。
- 关联任务取消。
- 磁盘溢写。

### 26.4 防止错误归属

当关联证据不足时，必须允许：

- Unassociated Method。
- Unattributed CPU Sample。
- Unknown Thread Context。
- Unknown JVM Instance。
- Unattributed Time。

不得为了界面完整性制造虚假关联。

---

## 27. 测试与验收

### 27.1 功能测试

| 编号 | 测试场景 |
|---|---|
| TC-001 | 完整 Trace 构建 |
| TC-002 | Parent Span 缺失 |
| TC-003 | 多 Root Trace |
| TC-004 | Span Link |
| TC-005 | Span 重复 |
| TC-006 | Trace ID 冲突 |
| TC-007 | JVM Instance 关联 |
| TC-008 | PID 复用 |
| TC-009 | 多 JVM 共用 Host |
| TC-010 | Span 与 Platform Thread 关联 |
| TC-011 | Span 与 Virtual Thread 关联 |
| TC-012 | Carrier Thread 切换 |
| TC-013 | CompletableFuture |
| TC-014 | Executor Queue Wait |
| TC-015 | Span 与 Method Execution 关联 |
| TC-016 | Profile Sample 关联 |
| TC-017 | 同线程多个 Span |
| TC-018 | Lock Wait 关联 |
| TC-019 | GC Pause 重叠 |
| TC-020 | Concurrent GC 关联 |
| TC-021 | JIT 事件关联 |
| TC-022 | 跨主机时钟偏差 |
| TC-023 | Trace Sampling |
| TC-024 | Trace Performance Breakdown |
| TC-025 | Trace Diff |
| TC-026 | 关联置信度冲突 |
| TC-027 | 大规模 Trace 图 |

### 27.2 正确性测试

必须验证：

1. Span 父子关系正确。
2. Span Link 不会错误转换为父子关系。
3. JVM Instance 身份不会因 PID 复用而冲突。
4. Virtual Thread 与 Carrier Thread 分离。
5. 方法调用关系不因时间重叠而被伪造。
6. CPU Sample 不会重复归属多个互斥上下文。
7. GC Pause 不会重复计入全局总延迟。
8. 并行子 Span 不会被简单串行累加。
9. 不完整 Trace 可以正常分析。
10. 关联证据能够追溯到原始数据。

### 27.3 性能测试

建议测试规模：

- 100 万 Span。
- 1000 万 Span。
- 1 亿 Span。
- 1000 万 Profile Sample。
- 100 万 Method Execution。
- 100 万 Cross-domain Correlation Edge。

测试指标：

- Trace Graph 构建吞吐量。
- Span Identity 解析耗时。
- JVM Instance 关联耗时。
- Method Correlation 吞吐量。
- Profile Sample 关联耗时。
- Trace Performance Breakdown 耗时。
- 查询延迟。
- 内存峰值。
- 磁盘占用。

---

## 28. 版本演进

### V1.0

实现：

- Trace/Span 标准模型。
- Trace Graph Builder。
- Time Alignment。
- JVM Instance Resolver。
- Thread/Task Correlator。
- Method Correlator。
- Profile Correlator。
- Basic GC/Lock Correlator。
- Trace Performance Breakdown。
- Correlation Evidence。

### V1.1

增强：

- 虚拟线程上下文关联。
- CompletableFuture 关联。
- 更完整的异步任务重建。
- GC 影响估算。
- Trace 级 CPU 热点。
- Trace 级方法热点。
- 服务级性能差分。

### V1.2

增强：

- 多 Trace 聚合分析。
- 服务依赖性能异常。
- 关联置信度规则优化。
- 多主机时间校准。
- 复杂异步链路分析。

### V2.0

探索：

- 请求级性能画像。
- 跨服务与 JVM 联合异常检测。
- Trace 驱动根因分析。
- Agent 自动生成请求性能诊断报告。

---

## 29. 最终架构决策

1. Trace/Span 与 JVM 内部执行实体保持独立。
2. Trace Graph 与 Method Call Graph 分离。
3. Trace ID 和 Span ID 使用来源系统定义的身份语义。
4. Span Parent/Child 与 Span Link 分离。
5. Trace 时间必须保留时钟来源和精度。
6. 跨主机关联必须考虑时钟偏差。
7. JVM Instance 不能只使用 PID 标识。
8. Span 可以关联多个线程和任务。
9. Virtual Thread 与 Carrier Thread 分离。
10. 一个 Span 可以包含多个方法执行。
11. 一个方法可以被多个 Span 调用。
12. 方法关联优先使用显式上下文。
13. 仅有时间重叠时只能建立候选关联。
14. CPU Sample 与 Span 的关联必须考虑线程和上下文。
15. CPU Sample 不得重复归属互斥执行上下文。
16. Span Duration 不等于 CPU Time。
17. GC Pause 重叠不自动等于请求根因。
18. 并行 Span 不得简单累加。
19. Unattributed Time 必须保留。
20. 所有跨域关联必须保留来源、证据和置信度。
21. Trace Sampling 和数据完整度必须纳入分析。
22. 最终性能根因由 JPA-04-012 统一判定。

---

## 30. 本规范交付物

| 交付物 | 说明 |
|---|---|
| Trace Model | Trace 领域模型 |
| Span Model | Span 领域模型 |
| Trace Graph Builder | Trace 图构建器 |
| Time Alignment Engine | 时间对齐引擎 |
| Runtime Instance Resolver | JVM 实例关联器 |
| Thread Correlator | 线程关联器 |
| Task Correlator | 任务关联器 |
| Method Correlator | 方法关联器 |
| Profile Correlator | Profile 关联器 |
| Lock Correlator | 锁事件关联器 |
| GC Correlator | GC 事件关联器 |
| Trace Performance Analyzer | Trace 性能分析器 |
| Correlation Evidence Engine | 关联证据引擎 |
| Trace Query API | Trace 查询接口 |
| Test Dataset | Trace 关联测试数据集 |
| Benchmark Suite | Trace 分析性能基准 |

**规范结论：JPA-04-009 建立分布式请求上下文与 JVM 内部运行行为之间的统一关联能力，使平台能够从 Trace/Span 深入到线程、任务、方法调用、CPU Profile、锁竞争和 GC 事件，为请求级性能画像、跨服务性能分析和证据驱动根因诊断提供基础。**