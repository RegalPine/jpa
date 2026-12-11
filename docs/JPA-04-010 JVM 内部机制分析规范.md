# JPA-04-010 JVM 内部机制分析规范

**文档编号**：JPA-04-010  
**文档名称**：JVM 内部机制分析规范  
**所属系列**：JPA-04 分析引擎  
**版本**：V1.0  
**状态**：初稿  
**技术基线**：Rust

**上游规范**：

- JPA-01-009《JVM 内部运行分析业务规范》
- JPA-01-011《性能根因分析业务规范》
- JPA-02-002《JVM 实例与运行环境本体规范》
- JPA-02-007《类与方法本体规范》
- JPA-02-009《JVM 事件本体规范》
- JPA-02-010《性能诊断与证据本体规范》
- JPA-02-011《时间与关联语义规范》
- JPA-02-012《统一性能数据模型规范》
- JPA-03-003《JFR 采集规范》
- JPA-03-004《Attach 与动态诊断规范》
- JPA-03-005《JVMTI Agent 规范》
- JPA-03-010《运行时探针与字节码增强规范》
- JPA-04-006《GC 分析引擎规范》
- JPA-04-008《方法调用分析规范》
- JPA-04-009《Trace 关联分析规范》

**下游规范**：

- JPA-04-011《性能异常检测规范》
- JPA-04-012《根因分析引擎规范》

---

## 1. 概述

### 1.1 建设背景

Java 应用的性能不仅由应用代码决定，还受到 JVM 内部运行机制的影响。

HotSpot JVM 在运行期间会持续执行：

- 类加载与类卸载。
- 字节码解释执行。
- JIT 编译。
- 分层编译。
- 方法内联。
- OSR 编译。
- 反优化。
- 代码缓存管理。
- Safepoint 协调。
- VM Operation。
- GC 与运行时内部任务。
- JVM 内部线程调度。

这些机制可能改变方法执行路径、CPU 消耗、线程停顿和应用延迟。

例如：

- 应用启动阶段 CPU 为什么持续偏高？
- 为什么某个方法在运行一段时间后突然变快？
- 为什么方法执行性能发生阶段性退化？
- 是否发生了频繁 Deoptimization？
- Code Cache 是否接近容量上限？
- Safepoint 是否导致请求延迟增长？
- 类加载是否异常增长？
- 类卸载是否正常？
- 某个 VM Operation 是否造成长时间停顿？
- JVM 内部线程是否占用了大量 CPU？

传统性能分析通常关注 CPU、内存、GC 和线程状态，难以将这些 JVM 内部行为统一解释。

因此，需要建立 JVM 内部机制分析引擎。

### 1.2 建设目标

本规范定义：

1. JVM 内部事件标准化。
2. JVM 内部线程分析。
3. JIT 编译事件分析。
4. 分层编译分析。
5. 方法内联分析。
6. OSR 编译分析。
7. Deoptimization 分析。
8. Code Cache 分析。
9. 类加载分析。
10. 类卸载分析。
11. ClassLoader 分析。
12. Safepoint 分析。
13. VM Operation 分析。
14. JVM 启动与预热分析。
15. JVM 内部 CPU 消耗分析。
16. JVM 内部事件与应用方法关联。
17. JVM 内部事件与 Trace 关联。
18. JVM 内部事件与 GC 关联。
19. JVM 内部异常模式识别。
20. JVM 内部机制诊断证据生成。

### 1.3 核心原则

- JVM 内部机制分析以观测证据为基础。
- HotSpot 是首要实现目标，但分析模型不应与 HotSpot 事件名称完全绑定。
- JVM 版本与实现差异必须通过能力声明处理。
- JIT Compilation 不等于方法执行。
- Deoptimization 不必然意味着性能问题。
- Safepoint 不等于 GC Pause。
- VM Operation 不必然引起全局停顿。
- Code Cache 使用率高不必然代表异常。
- 类加载数量增长不必然代表类加载泄漏。
- 类卸载减少不必然代表内存泄漏。
- JVM 内部线程 CPU 消耗必须与应用线程 CPU 消耗分离。
- 时间重叠不等于因果关系。
- 无法观测的内部状态不得通过推测补全。

---

## 2. 分析范围与边界

### 2.1 分析范围

| 能力域 | 分析对象 |
|---|---|
| JVM Runtime | JVM 生命周期和运行状态 |
| JIT Compilation | 编译任务、编译结果 |
| Tiered Compilation | C1/C2 分层编译 |
| Method Inlining | 方法内联 |
| OSR | 栈上替换编译 |
| Deoptimization | 反优化 |
| Code Cache | 编译代码缓存 |
| Class Loading | 类加载 |
| Class Unloading | 类卸载 |
| ClassLoader | 类加载器 |
| Safepoint | 安全点协调 |
| VM Operation | JVM 内部操作 |
| Internal Thread | JVM 内部线程 |
| Runtime CPU | JVM 内部 CPU 消耗 |

### 2.2 分析边界

本引擎负责：

- JVM 内部事件解析。
- JVM 内部事件标准化。
- JVM 内部机制状态重建。
- JIT 编译状态分析。
- 方法编译状态分析。
- 类加载生命周期分析。
- Safepoint 和 VM Operation 分析。
- JVM 内部线程分析。
- 与应用性能数据关联。
- 异常候选和证据生成。

本引擎不负责：

- JVM 编译器实现。
- JVM 垃圾收集器实现。
- JVM 源码级调试器。
- 字节码反编译。
- 机器码反汇编引擎。
- JVM 参数自动调优。
- 自动修改 JVM 运行参数。
- 自动执行高风险 JVM 操作。

### 2.3 与其他分析引擎的边界

| 引擎 | 负责内容 |
|---|---|
| JPA-04-006 | GC 事件和垃圾回收分析 |
| JPA-04-008 | Java 方法调用与执行分析 |
| JPA-04-009 | Trace 与 JVM 内部事件关联 |
| JPA-04-010 | JVM 内部机制分析 |
| JPA-04-011 | 跨领域性能异常检测 |
| JPA-04-012 | 综合根因分析 |

---

## 3. JVM 内部机制总体模型

### 3.1 机制分类

```mermaid
flowchart TD
    A["JVM Internal Mechanisms"]
    B["Execution Engine"]
    C["Compilation"]
    D["Class Runtime"]
    E["Safepoint Coordination"]
    F["VM Operations"]
    G["Internal Threads"]
    H["Code Cache"]

    A --> B
    A --> C
    A --> D
    A --> E
    A --> F
    A --> G
    C --> H
```

### 3.2 运行机制关联

```mermaid
flowchart TD
    A["Application Method"]
    B["Interpreter"]
    C["JIT Compilation"]
    D["Compiled Method"]
    E["Inlining"]
    F["Deoptimization"]
    G["Code Cache"]
    H["Safepoint"]
    I["VM Operation"]

    A --> B
    B --> C
    C --> D
    D --> E
    E --> F
    C --> G
    F --> H
    H --> I
```

该图表示可能存在的机制关系，不表示所有 JVM 运行过程都必须经过这些步骤。

### 3.3 机制分析对象

```text
JVMInternalRuntime
├── JVM Instance
├── Runtime Version
├── Runtime Capabilities
├── Execution Engine
├── Compilation State
├── Class Runtime State
├── Safepoint State
├── VM Operation State
├── Internal Thread State
└── Code Cache State
```

---

## 4. JVM 内部事件模型

### 4.1 事件分类

统一定义以下事件类别：

| Event Category | 说明 |
|---|---|
| JVM_STARTUP | JVM 启动 |
| JVM_SHUTDOWN | JVM 关闭 |
| CLASS_LOAD | 类加载 |
| CLASS_UNLOAD | 类卸载 |
| CLASS_REDEFINE | 类重新定义 |
| COMPILATION | JIT 编译 |
| COMPILATION_FAILURE | 编译失败 |
| INLINE | 方法内联 |
| OSR_COMPILATION | OSR 编译 |
| DEOPTIMIZATION | 反优化 |
| CODE_CACHE | Code Cache 变化 |
| SAFEPOINT | Safepoint |
| VM_OPERATION | VM Operation |
| INTERNAL_THREAD | JVM 内部线程活动 |
| RUNTIME_WARNING | JVM 运行时警告 |

### 4.2 Internal Event

```text
JVMInternalEvent
├── Event ID
├── JVM Instance ID
├── Event Type
├── Event Category
├── Start Timestamp
├── End Timestamp
├── Duration
├── Thread Identity
├── Method Identity
├── Class Identity
├── Event Attributes
├── Source
├── Source Version
└── Quality
```

### 4.3 事件精度

必须支持：

- EXACT_EVENT：明确事件。
- RUNTIME_EVENT：JVM 运行时事件。
- SAMPLE：统计采样。
- SNAPSHOT：状态快照。
- INFERRED：推断结果。

不能把 Snapshot 当作连续事件流。

### 4.4 事件来源

支持：

- JFR。
- JVM Logging。
- JMX。
- JVMTI。
- HotSpot Diagnostic Interface。
- Thread Dump。
- CPU Profiler。
- Operating System Profiler。

每种来源必须声明：

- 支持的 JVM 版本。
- 支持的事件类型。
- 时间精度。
- 数据完整度。
- 采集开销。
- 是否需要启动参数。
- 是否需要动态 Attach。

---

## 5. JVM 内部线程分析

### 5.1 分析目标

识别 JVM 内部线程的活动状态和资源消耗。

### 5.2 线程分类

支持：

- VM Thread。
- GC Thread。
- Compiler Thread。
- Concurrent GC Thread。
- Reference Handler。
- Finalizer。
- Signal Dispatcher。
- Service Thread。
- Sweeper Thread。
- Watcher Thread。
- Attach Listener。
- 其他 JVM 实现内部线程。

线程名称可能随 JVM 版本和实现变化。

不能仅依靠线程名称确定线程类型。

### 5.3 线程身份

```text
JVMInternalThread
├── JVM Instance ID
├── OS Thread ID
├── Java Thread ID
├── Thread Name
├── Thread Type
├── Lifecycle
├── CPU Time
├── State
└── Source
```

### 5.4 CPU 分析

支持：

- Internal Thread CPU Time。
- Compiler Thread CPU Time。
- GC Thread CPU Time。
- VM Thread CPU Time。
- Internal Thread CPU Share。

必须区分：

- CPU Time。
- Wall-clock Time。
- Thread State Duration。
- Sampling Weight。

### 5.5 线程活动分析

分析：

- 活动频率。
- CPU 消耗趋势。
- 长时间运行任务。
- 线程池式内部执行活动。
- 线程创建和退出。
- 线程状态变化。

### 5.6 注意事项

- JVM 内部线程 CPU 高不一定意味着异常。
- 编译线程活动可能是正常预热行为。
- GC 线程活动应结合 JPA-04-006 分析。
- VM Thread 活动必须结合具体 VM Operation。
- 不同 JVM 实现的线程名称不能直接互相比较。

---

## 6. JIT 编译分析

### 6.1 分析目标

分析 Java 方法从解释执行到机器码执行的编译过程。

### 6.2 编译事件

支持：

- Compilation Request。
- Compilation Start。
- Compilation Success。
- Compilation Failure。
- Compilation Abort。
- Compilation Invalidation。
- Compilation Queue。

### 6.3 编译任务模型

```text
CompilationTask
├── Compilation ID
├── JVM Instance ID
├── Method Identity
├── Compilation Level
├── Compiler Type
├── Compilation Thread
├── Queue Time
├── Start Time
├── End Time
├── Duration
├── Code Size
├── Result
└── Failure Reason
```

### 6.4 编译层级

HotSpot 分层编译常见层级：

| Level | 常见含义 |
|---|---|
| 0 | 解释执行 |
| 1 | C1 简单编译 |
| 2 | C1 受限 Profiling |
| 3 | C1 完整 Profiling |
| 4 | C2 优化编译 |

实际语义必须结合 JVM 版本和编译器配置确认。

不能假定所有 JVM 都采用上述层级。

### 6.5 编译耗时

支持：

\[
CompilationDuration=EndTime-StartTime
\]

并分析：

- 平均编译耗时。
- 编译耗时分布。
- 编译队列等待。
- 编译失败率。
- 编译线程 CPU。
- 编译代码大小。

### 6.6 编译热点

识别：

- 高频编译方法。
- 高编译耗时方法。
- 重复编译方法。
- 编译失败方法。
- 编译后性能变化明显的方法。

### 6.7 编译与应用性能关联

需要结合：

- Method Execution。
- CPU Profile。
- Request Latency。
- Application Throughput。
- JVM Startup Time。

不能直接将编译耗时视为应用请求耗时。

---

## 7. 分层编译分析

### 7.1 分析目标

分析方法在不同编译层级之间的迁移。

### 7.2 编译层级状态

```text
MethodCompilationState
├── Method Identity
├── Current Level
├── Previous Level
├── Compilation History
├── Compiled Code Version
├── Last Compilation Time
└── State Confidence
```

### 7.3 状态迁移

```mermaid
stateDiagram-v2
    [*] --> Interpreter
    Interpreter --> C1Level1
    C1Level1 --> C1Level2
    C1Level2 --> C1Level3
    C1Level3 --> C2Level4
    C2Level4 --> Deoptimized
    Deoptimized --> Interpreter
    Deoptimized --> C1Level3
```

此图是概念状态模型。真实 JVM 可能存在不同迁移路径。

### 7.4 分析指标

- Level Transition Count。
- Level Promotion Count。
- Level Demotion Count。
- Compilation Frequency。
- Compilation Duration。
- Deoptimization Count。
- Recompilation Count。

### 7.5 异常候选

识别：

- 频繁层级切换。
- 重复编译。
- 编译失败集中。
- 编译队列持续增长。
- 热点方法长期未达到预期编译层级。

以上均为异常候选，必须结合运行负载和 JVM 配置解释。

---

## 8. 方法内联分析

### 8.1 分析目标

识别 JIT 是否将被调用方法内联到调用者中。

### 8.2 内联事件

支持：

- Inline Success。
- Inline Failure。
- Inline Decision。
- Inline Depth。
- Inline Size。
- Inline Limit。

### 8.3 内联关系

```text
InliningRelation
├── Caller Method
├── Callee Method
├── Compiled Method
├── Inline Depth
├── Compilation ID
├── Decision
├── Reason
└── Source
```

### 8.4 内联分析

支持：

- 内联成功率。
- 内联失败原因。
- 内联深度分布。
- 内联方法数量。
- 内联后的调用路径变化。

### 8.5 常见内联限制候选

- 方法体过大。
- 调用点类型信息不足。
- 多态调用。
- 编译预算限制。
- 内联深度限制。
- 编译器优化策略限制。

实际原因应以 JVM 提供的事件或日志为依据。

### 8.6 内联与 Profile

JIT 内联会使物理机器码栈帧与逻辑 Java 调用栈不同。

分析系统必须支持：

- Physical Frame。
- Logical Inline Frame。
- Inline Tree。

不能将内联方法错误地当作不存在。

---

## 9. OSR 编译分析

### 9.1 分析目标

识别方法在运行过程中通过 On-Stack Replacement 进入编译代码执行的过程。

### 9.2 OSR 事件

```text
OSRCompilationEvent
├── Method Identity
├── Compilation ID
├── OSR Entry BCI
├── Compilation Level
├── Start Time
├── End Time
└── Result
```

### 9.3 分析内容

- OSR 编译次数。
- OSR 编译耗时。
- OSR 入口位置。
- OSR 编译失败。
- OSR 后执行状态。
- OSR 与循环热点关联。

### 9.4 注意事项

OSR 不等于普通方法入口编译。

不能仅根据一个方法出现多次编译，就判断发生了 OSR。

---

## 10. Deoptimization 分析

### 10.1 分析目标

识别已编译代码因运行条件变化而退出优化执行路径的情况。

### 10.2 Deoptimization 类型

必须根据 JVM 实际事件和实现支持情况识别：

- Uncommon Trap。
- Speculation Failure。
- Type Profile Mismatch。
- Class Hierarchy Change。
- Dependency Invalidation。
- Other Runtime Deoptimization。

### 10.3 事件模型

```text
DeoptimizationEvent
├── Event ID
├── JVM Instance
├── Method Identity
├── Compiled Method
├── Compilation ID
├── Deoptimization Reason
├── Deoptimization Action
├── BCI
├── Timestamp
└── Source
```

### 10.4 分析指标

- Deoptimization Count。
- Deoptimization Rate。
- Deoptimization Reason Distribution。
- Recompilation Count。
- Deoptimization Hot Methods。
- Deoptimization CPU Impact Candidate。

### 10.5 高频反优化

可能导致：

- 编译代码失效。
- 方法执行路径变化。
- 重新解释执行。
- 重新编译。
- CPU 开销增加。

但 Deoptimization 并不必然造成可见性能退化。

必须结合：

- 请求延迟。
- CPU Profile。
- 编译线程活动。
- 方法调用频率。
- 编译历史。

### 10.6 反优化事件关联

应关联：

- Method Identity。
- Compilation ID。
- Class Definition Version。
- JIT 编译事件。
- CPU Profile。
- Trace Span。

---

## 11. Code Cache 分析

### 11.1 分析目标

分析 JVM 存储编译代码的内存区域及其运行状态。

### 11.2 分析对象

支持：

- Code Cache Total Capacity。
- Used Capacity。
- Free Capacity。
- Code Cache Occupancy。
- Reserved Capacity。
- Segment Information。
- Sweeper Activity。

不同 JVM 版本可能采用不同 Code Cache 分区和管理方式。

### 11.3 核心指标

\[
Occupancy=\frac{UsedCapacity}{TotalCapacity}
\]

\[
FreeCapacity=TotalCapacity-UsedCapacity
\]

### 11.4 分析内容

- 使用率变化。
- 增长速率。
- 分区使用情况。
- 编译代码增长。
- Code Cache Flush。
- Sweeper 活动。
- 编译受限事件。
- Code Cache 容量耗尽候选。

### 11.5 Code Cache 压力

重点识别：

- Code Cache 接近容量上限。
- Code Cache 持续增长。
- 编译失败与 Code Cache 状态关联。
- Code Cache Flush 频繁。
- 编译器活动异常。

### 11.6 诊断限制

Code Cache 使用率高不一定意味着异常。

必须结合：

- 编译代码数量。
- JVM 运行时间。
- 应用工作负载。
- 编译失败事件。
- Code Cache 分区。
- JVM 参数。

---

## 12. 类加载分析

### 12.1 分析目标

分析 JVM 类加载活动及其对内存和启动性能的影响。

### 12.2 类加载事件

支持：

- Class Load Request。
- Class Load Start。
- Class Load Success。
- Class Load Failure。
- Class Redefinition。
- Class Transformation。

### 12.3 Class Identity

必须采用 JPA-02-007 定义的 Class Identity。

至少包括：

- JVM Instance。
- ClassLoader Identity。
- Class Name。
- Class Definition Version。

不能仅通过类名识别类实例。

### 12.4 类加载指标

- Loaded Class Count。
- Class Load Rate。
- Class Load Duration。
- Class Load Failure Count。
- Class Redefinition Count。
- ClassLoader Count。

### 12.5 类加载阶段

支持：

- JVM Startup。
- Application Initialization。
- Warmup。
- Steady State。
- Dynamic Loading。
- Shutdown。

### 12.6 类加载热点

识别：

- 高频动态加载。
- 单位时间大量类加载。
- 类加载耗时异常。
- 类加载失败集中。
- 特定 ClassLoader 加载数量异常。

### 12.7 类加载分析限制

类加载数量增长可能是：

- 正常业务初始化。
- 动态代理。
- Lambda 生成。
- 框架增强。
- 插件加载。
- 热部署。

不能仅凭类数量增长判定 ClassLoader Leak。

---

## 13. 类卸载分析

### 13.1 分析目标

分析类定义及其 ClassLoader 生命周期结束后的卸载情况。

### 13.2 类卸载事件

支持：

- Class Unload。
- ClassLoader Lifecycle End。
- Class Unload Count。
- Unload Duration（来源支持时）。

### 13.3 分析指标

- Unloaded Class Count。
- Class Unload Rate。
- Loaded/Unloaded Delta。
- ClassLoader Lifecycle。
- Metaspace Usage。
- Class Unload Frequency。

### 13.4 ClassLoader 分析

```text
ClassLoaderAnalysis
├── ClassLoader Identity
├── Parent ClassLoader
├── Loaded Class Count
├── Unloaded Class Count
├── Lifecycle
├── Metaspace Contribution
├── Reference Evidence
└── Retention Candidate
```

### 13.5 类加载器泄漏候选

需要综合：

- ClassLoader 长期存活。
- 类数量持续增长。
- Metaspace 持续增长。
- ClassLoader 存在不可释放引用。
- 类卸载长期未发生。
- Heap Dump 中的 GC Root 引用链。

### 13.6 诊断限制

单独的 Class Unload 数量不能证明类加载器泄漏。

必须结合 JPA-04-005 支配树与引用链分析能力。

---

## 14. Safepoint 分析

### 14.1 分析目标

分析 JVM 为协调特定全局操作而建立的安全点。

### 14.2 Safepoint 生命周期

```text
SafepointEvent
├── Safepoint ID
├── JVM Instance
├── Trigger
├── Request Time
├── Synchronization Start
├── Safepoint Enter
├── Operation Start
├── Operation End
├── Safepoint Exit
└── Duration
```

实际可获得字段取决于 JVM 版本和事件来源。

### 14.3 时间分解

建议区分：

- Time To Safepoint。
- Safepoint Synchronization Time。
- VM Operation Time。
- Safepoint Exit Time。
- Total Safepoint Time。

不能把这些时间混为一个 GC Pause 指标。

### 14.4 Time To Safepoint

表示 JVM 发起安全点请求后，等待相关线程到达安全点所经历的时间。

可能受到：

- 长时间运行的 Native Code。
- 不及时到达安全点的执行路径。
- 线程状态。
- JVM 内部协调过程。

等因素影响。

### 14.5 Safepoint 分析指标

- Safepoint Count。
- Total Safepoint Time。
- Average Safepoint Time。
- Maximum Safepoint Time。
- Time To Safepoint。
- Synchronization Time。
- Safepoint Trigger Distribution。

### 14.6 Safepoint 与 GC

GC 可能需要 Safepoint，但并不是所有 Safepoint 都是 GC。

必须识别触发原因。

### 14.7 异常候选

- 单次 Safepoint 时间异常。
- Time To Safepoint 持续增长。
- Safepoint 频率异常。
- 非 GC Safepoint 耗时异常。
- Safepoint 期间请求延迟异常。

---

## 15. VM Operation 分析

### 15.1 分析目标

分析 HotSpot VM Thread 执行的内部操作。

### 15.2 VM Operation 模型

```text
VMOperation
├── Operation ID
├── JVM Instance
├── Operation Type
├── Request Time
├── Start Time
├── End Time
├── Duration
├── Safepoint Required
├── Trigger
└── Source
```

### 15.3 分析维度

- VM Operation Count。
- Operation Duration。
- Operation Type Distribution。
- Safepoint Requirement。
- VM Thread CPU。
- Long-running Operation。

### 15.4 分析场景

识别：

- 频繁 VM Operation。
- 长时间 VM Operation。
- VM Operation 与 Safepoint 的关系。
- VM Operation 与应用延迟的时间关联。
- VM Operation 与 GC、类加载和代码缓存事件的关联。

### 15.5 注意事项

并非所有 VM Operation 都要求全局 Safepoint。

不能仅根据 VM Operation 名称推断其影响范围。

---

## 16. JVM 启动与预热分析

### 16.1 分析目标

分析 JVM 启动后从初始执行状态进入稳定运行状态的过程。

### 16.2 生命周期阶段

```mermaid
stateDiagram-v2
    [*] --> JVMStartup
    JVMStartup --> ClassLoading
    ClassLoading --> ApplicationInitialization
    ApplicationInitialization --> Warmup
    Warmup --> SteadyState
    SteadyState --> Shutdown
    Shutdown --> [*]
```

实际运行中这些阶段可能重叠，不能把它们视为严格互斥的 JVM 状态。

### 16.3 预热指标

- Class Load Rate。
- Compilation Rate。
- Compilation Queue。
- Compiler Thread CPU。
- Code Cache Usage。
- Application CPU。
- Throughput。
- Response Time。
- Allocation Rate。
- GC Frequency。

### 16.4 稳态判断

稳态判断应结合多个窗口的指标变化。

不能仅凭 JVM 启动后经过固定时间就认定预热完成。

### 16.5 预热差异

比较不同 JVM 启动过程时，应控制：

- JDK 版本。
- JVM 参数。
- 应用版本。
- 工作负载。
- 容器资源。
- CPU 配额。
- 类路径和依赖。
- Profile 采集方式。

---

## 17. JVM 内部 CPU 分析

### 17.1 分析目标

识别 JVM 内部机制本身消耗的 CPU。

### 17.2 CPU 分类

支持：

- Application Thread CPU。
- Compiler Thread CPU。
- GC Thread CPU。
- VM Thread CPU。
- Other Internal Thread CPU。
- Native Runtime CPU。

### 17.3 分析模型

```text
JVMCPUProfile
├── JVM Instance
├── Time Window
├── Application CPU
├── Compiler CPU
├── GC CPU
├── VM CPU
├── Other Internal CPU
├── Attribution Quality
└── Source
```

### 17.4 CPU 归属

应通过：

- Thread Identity。
- OS Thread ID。
- JVM Thread Metadata。
- Profile Stack。
- Runtime Event。

确定 CPU 所属类别。

未知类别必须保留为 Unknown。

### 17.5 CPU 占比

在采样窗口、CPU 计量范围一致的情况下，可以计算：

\[
InternalCPUShare=
\frac{InternalCPUTime}{JVMCPUTime}
\]

必须说明 JVMCPUTime 的统计口径。

### 17.6 诊断场景

识别：

- 编译线程 CPU 占用高。
- GC 线程 CPU 占用高。
- VM Thread CPU 异常。
- 内部线程 CPU 持续增长。
- 应用 CPU 与内部 CPU 的结构变化。

---

## 18. JVM 内部事件跨域关联

### 18.1 与方法分析关联

关联：

- Method Identity。
- Method Execution。
- Compilation Event。
- Deoptimization Event。
- Inlining Relation。

分析某个方法的编译状态与运行性能之间的关系。

### 18.2 与 CPU Profile 关联

关联：

- Compiler Thread Stack。
- VM Thread Stack。
- Application Thread Stack。
- Method Frame。
- Native Frame。

识别 JVM 内部 CPU 热点。

### 18.3 与 GC 分析关联

关联：

- GC Cycle。
- GC Phase。
- Safepoint。
- VM Operation。
- GC Thread。

避免重复统计同一个 GC Pause。

### 18.4 与 Trace 分析关联

关联：

- Trace ID。
- Span ID。
- JVM Instance。
- Method Execution。
- Safepoint。
- Deoptimization。
- Class Loading。

为请求级 JVM 内部事件分析提供依据。

### 18.5 与内存分析关联

关联：

- Metaspace Usage。
- ClassLoader。
- Loaded Class。
- Unloaded Class。
- Code Cache。
- Heap Dump。

ClassLoader 引用链分析由内存分析引擎提供。

### 18.6 关联原则

所有关联都应包含：

- Source Entity。
- Target Entity。
- Relation Type。
- Evidence。
- Confidence。
- Time Uncertainty。

---

## 19. JVM 内部异常候选检测

### 19.1 异常类型

支持：

- Compilation Spike。
- Compilation Queue Growth。
- Frequent Deoptimization。
- Recompilation Spike。
- Code Cache Pressure。
- Class Loading Spike。
- ClassLoader Growth。
- Class Unloading Anomaly。
- Long Safepoint。
- Long Time To Safepoint。
- VM Operation Spike。
- Internal Thread CPU Spike。

### 19.2 异常判断

应结合：

- 当前值。
- 历史基线。
- 变化速率。
- 事件频率。
- 持续时间。
- 应用负载。
- JVM 版本。
- JVM 参数。

### 19.3 诊断输出

```text
JVMInternalFinding
├── Finding ID
├── JVM Instance
├── Event Type
├── Time Window
├── Anomaly Type
├── Observed Value
├── Baseline Value
├── Deviation
├── Related Methods
├── Related Threads
├── Related Spans
├── Evidence
└── Confidence
```

### 19.4 异常与根因区别

JVM 内部异常候选不是最终根因。

例如：

- Deoptimization 增加，不等于它就是请求变慢的原因。
- Safepoint 增加，不等于应用延迟必然增长。
- Code Cache 使用率高，不等于代码缓存已经成为瓶颈。
- 类加载增加，不等于 ClassLoader 泄漏。

---

## 20. 数据质量与能力兼容

### 20.1 JVM 版本兼容

重点支持：

- JDK 8。
- JDK 11。
- JDK 17。
- JDK 21。
- JDK 25。

实际事件能力必须根据 JVM 发行版和运行版本动态检测。

### 20.2 能力声明

```text
JVMInternalCapability
├── JFR Event Support
├── JIT Event Support
├── Deoptimization Support
├── Inline Event Support
├── Code Cache Support
├── Class Load Support
├── Class Unload Support
├── Safepoint Support
├── VM Operation Support
└── Internal Thread Support
```

### 20.3 数据质量

支持：

- COMPLETE。
- PARTIAL。
- LOW_CONFIDENCE。
- UNSUPPORTED。
- UNAVAILABLE。

### 20.4 事件缺失

事件未出现可能意味着：

- JVM 未发生该事件。
- 采集未启用。
- 当前 JVM 不支持。
- 采集器未解析。
- 事件丢失。

不能将“没有采集到事件”直接解释为“事件没有发生”。

---

## 21. 统一数据模型

### 21.1 核心实体

| 实体 | 说明 |
|---|---|
| JVMInternalEvent | JVM 内部事件 |
| JVMInternalThread | JVM 内部线程 |
| CompilationTask | JIT 编译任务 |
| MethodCompilationState | 方法编译状态 |
| InliningRelation | 方法内联关系 |
| OSRCompilationEvent | OSR 编译事件 |
| DeoptimizationEvent | 反优化事件 |
| CodeCacheSnapshot | Code Cache 状态快照 |
| ClassLoadEvent | 类加载事件 |
| ClassUnloadEvent | 类卸载事件 |
| ClassLoaderAnalysis | 类加载器分析 |
| SafepointEvent | Safepoint 事件 |
| VMOperation | VM Operation |
| JVMWarmupProfile | JVM 预热画像 |
| JVMCPUProfile | JVM 内部 CPU 画像 |
| JVMInternalFinding | JVM 内部异常发现 |

### 21.2 关系模型

```mermaid
erDiagram
    JVM_INSTANCE ||--o{ JVM_INTERNAL_EVENT : generates
    JVM_INSTANCE ||--o{ JVM_INTERNAL_THREAD : owns
    JVM_INTERNAL_EVENT ||--o{ COMPILATION_TASK : includes
    COMPILATION_TASK }o--|| METHOD_IDENTITY : compiles
    METHOD_IDENTITY ||--o{ DEOPTIMIZATION_EVENT : experiences
    METHOD_IDENTITY ||--o{ INLINING_RELATION : participates
    JVM_INSTANCE ||--o{ CODE_CACHE_SNAPSHOT : observes
    JVM_INSTANCE ||--o{ CLASS_LOAD_EVENT : loads
    JVM_INSTANCE ||--o{ CLASS_UNLOAD_EVENT : unloads
    JVM_INSTANCE ||--o{ SAFEPOINT_EVENT : coordinates
    JVM_INSTANCE ||--o{ VM_OPERATION : executes
    JVM_INSTANCE ||--o{ JVM_INTERNAL_FINDING : produces
```

### 21.3 数据约束

- 所有事件必须归属于明确或未知的 JVM Instance。
- Method Identity 必须遵循 JPA-02-007。
- Compilation ID 在其来源定义的作用域内唯一。
- Class Identity 必须包含 ClassLoader 语义。
- Safepoint 与 VM Operation 分开建模。
- Code Cache Snapshot 不得伪装为连续事件。
- 推断数据必须标记 INFERRED。
- 原始事件必须能够追溯。

---

## 22. 存储设计

### 22.1 JVM 内部事件

```sql
CREATE TABLE jvm_internal_event (
    id TEXT PRIMARY KEY,
    jvm_instance_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    start_time TEXT,
    end_time TEXT,
    duration_ns INTEGER,
    thread_id TEXT,
    method_identity_id TEXT,
    class_identity_id TEXT,
    source_id TEXT NOT NULL,
    quality TEXT NOT NULL
);
```

### 22.2 编译事件

```sql
CREATE TABLE compilation_task (
    id TEXT PRIMARY KEY,
    jvm_instance_id TEXT NOT NULL,
    compilation_id TEXT,
    method_identity_id TEXT,
    compilation_level INTEGER,
    compiler_type TEXT,
    queue_time_ns INTEGER,
    duration_ns INTEGER,
    result TEXT,
    failure_reason TEXT
);
```

### 22.3 Safepoint 事件

```sql
CREATE TABLE safepoint_event (
    id TEXT PRIMARY KEY,
    jvm_instance_id TEXT NOT NULL,
    trigger TEXT,
    request_time TEXT,
    enter_time TEXT,
    operation_start_time TEXT,
    operation_end_time TEXT,
    exit_time TEXT,
    total_duration_ns INTEGER,
    source_id TEXT NOT NULL
);
```

### 22.4 Code Cache 快照

```sql
CREATE TABLE code_cache_snapshot (
    id TEXT PRIMARY KEY,
    jvm_instance_id TEXT NOT NULL,
    timestamp TEXT NOT NULL,
    total_capacity INTEGER,
    used_capacity INTEGER,
    free_capacity INTEGER,
    source_id TEXT NOT NULL
);
```

### 22.5 存储原则

- SQLite 保存事件元数据和状态快照。
- 高频事件支持批量写入。
- 原始 JFR 和日志保留为文件 Artifact。
- 大规模事件可使用列式存储。
- 时间窗口和 JVM Instance 建立复合索引。
- 事件数据与分析结果分离。
- 所有派生数据保留分析规则版本。

---

## 23. Rust 模块设计

### 23.1 模块结构

```text
jvm-internal-analysis/
├── internal-model/
│   ├── event.rs
│   ├── thread.rs
│   ├── runtime.rs
│   └── capability.rs
├── event-normalizer/
│   ├── jfr_normalizer.rs
│   ├── jvm_log_normalizer.rs
│   └── event_mapper.rs
├── internal-thread/
│   ├── thread_classifier.rs
│   ├── thread_cpu.rs
│   └── thread_lifecycle.rs
├── jit-analysis/
│   ├── compilation.rs
│   ├── tiered_compilation.rs
│   ├── compilation_queue.rs
│   └── compilation_history.rs
├── inlining-analysis/
│   ├── inline_tree.rs
│   └── inline_decision.rs
├── osr-analysis/
│   └── osr_event.rs
├── deoptimization-analysis/
│   ├── deopt_event.rs
│   └── deopt_pattern.rs
├── code-cache-analysis/
│   ├── cache_snapshot.rs
│   └── cache_pressure.rs
├── class-runtime/
│   ├── class_loading.rs
│   ├── class_unloading.rs
│   └── classloader_analysis.rs
├── safepoint-analysis/
│   ├── safepoint.rs
│   └── time_to_safepoint.rs
├── vm-operation/
│   ├── vm_operation.rs
│   └── operation_classifier.rs
├── warmup-analysis/
│   ├── warmup.rs
│   └── steady_state.rs
├── internal-cpu/
│   ├── cpu_attribution.rs
│   └── cpu_breakdown.rs
├── cross-domain/
│   ├── method_linker.rs
│   ├── trace_linker.rs
│   ├── gc_linker.rs
│   └── memory_linker.rs
├── anomaly-candidates/
│   ├── detector.rs
│   └── finding.rs
└── internal-api/
    ├── event_query.rs
    └── analysis_api.rs
```

### 23.2 核心 Trait

```rust
pub trait JVMInternalEventAnalyzer {
    fn analyze(
        &self,
        events: &[JVMInternalEvent],
    ) -> Result<JVMInternalAnalysisResult, AnalysisError>;
}

pub trait CompilationAnalyzer {
    fn analyze(
        &self,
        tasks: &[CompilationTask],
    ) -> Result<CompilationAnalysis, AnalysisError>;
}

pub trait DeoptimizationAnalyzer {
    fn analyze(
        &self,
        events: &[DeoptimizationEvent],
    ) -> Result<DeoptimizationAnalysis, AnalysisError>;
}

pub trait SafepointAnalyzer {
    fn analyze(
        &self,
        events: &[SafepointEvent],
    ) -> Result<SafepointAnalysis, AnalysisError>;
}

pub trait CodeCacheAnalyzer {
    fn analyze(
        &self,
        snapshots: &[CodeCacheSnapshot],
    ) -> Result<CodeCacheAnalysis, AnalysisError>;
}

pub trait JVMInternalCorrelator {
    fn correlate(
        &self,
        context: &JVMInternalAnalysisContext,
    ) -> Result<Vec<CorrelationResult>, AnalysisError>;
}
```

### 23.3 设计要求

- 核心领域模型不得依赖具体 JFR Parser。
- 事件解析与分析算法分离。
- JVM 版本差异通过 Adapter 处理。
- 规则检测支持版本化。
- 大规模事件支持流式处理。
- 分析任务支持取消。
- 所有分析结果能够追溯原始事件。

---

## 24. 对外接口

### 24.1 JVM 内部事件

```text
GET /api/v1/jvm-internal/events
GET /api/v1/jvm-internal/events/{eventId}
GET /api/v1/jvm-internal/capabilities
```

### 24.2 JIT 分析

```text
GET /api/v1/jvm-internal/compilation
GET /api/v1/jvm-internal/compilation/{methodId}
GET /api/v1/jvm-internal/compilation/queue
GET /api/v1/jvm-internal/deoptimization
GET /api/v1/jvm-internal/inlining
GET /api/v1/jvm-internal/osr
```

### 24.3 Code Cache 分析

```text
GET /api/v1/jvm-internal/code-cache
GET /api/v1/jvm-internal/code-cache/history
GET /api/v1/jvm-internal/code-cache/pressure
```

### 24.4 类加载分析

```text
GET /api/v1/jvm-internal/class-loading
GET /api/v1/jvm-internal/class-unloading
GET /api/v1/jvm-internal/classloaders
GET /api/v1/jvm-internal/classloaders/{classLoaderId}
```

### 24.5 Safepoint 分析

```text
GET /api/v1/jvm-internal/safepoints
GET /api/v1/jvm-internal/safepoints/{eventId}
GET /api/v1/jvm-internal/vm-operations
```

### 24.6 综合分析

```text
POST /api/v1/jvm-internal/analysis
GET /api/v1/jvm-internal/analysis/{taskId}
GET /api/v1/jvm-internal/analysis/{taskId}/findings
GET /api/v1/jvm-internal/analysis/{taskId}/report
```

---

## 25. 安全与资源控制

### 25.1 采集权限

只读分析优先。

需要修改 JVM 启动参数、动态加载 Agent 或启用高开销日志时，必须明确授权。

### 25.2 采集开销

不同采集方式的开销不同。

必须记录：

- 采集方式。
- 事件类型。
- 事件频率。
- 缓冲区大小。
- 丢失事件数量。
- 采集持续时间。
- 目标 JVM 负载。

### 25.3 生产环境保护

禁止未经授权执行：

- 任意 JVM 参数修改。
- 任意 Agent 加载。
- 无限量事件采集。
- 无限制运行时日志。
- 高开销方法插桩。

### 25.4 资源控制

限制：

- 事件数量。
- 事件保留时间。
- 分析窗口。
- 编译历史数量。
- 类加载事件数量。
- 关联边数量。
- 查询扫描范围。
- 内存峰值。

---

## 26. 测试与验收

### 26.1 功能测试

| 编号 | 测试场景 |
|---|---|
| TC-001 | JVM 内部事件解析 |
| TC-002 | JVM 内部线程分类 |
| TC-003 | 编译事件解析 |
| TC-004 | 分层编译状态重建 |
| TC-005 | 方法内联关系分析 |
| TC-006 | OSR 编译分析 |
| TC-007 | Deoptimization 分析 |
| TC-008 | Code Cache 快照分析 |
| TC-009 | Code Cache 压力识别 |
| TC-010 | 类加载分析 |
| TC-011 | 类卸载分析 |
| TC-012 | ClassLoader 生命周期 |
| TC-013 | Safepoint 分析 |
| TC-014 | Time To Safepoint 分析 |
| TC-015 | VM Operation 分析 |
| TC-016 | JVM 启动与预热分析 |
| TC-017 | JVM 内部 CPU 分析 |
| TC-018 | 方法关联 |
| TC-019 | Trace 关联 |
| TC-020 | GC 关联 |
| TC-021 | 不完整事件数据 |
| TC-022 | 不同 JDK 版本兼容 |

### 26.2 正确性验收

必须验证：

1. 不同 JVM 版本的事件差异不会造成错误解析。
2. 编译层级状态不会被错误推断。
3. Inline Frame 与物理栈帧正确区分。
4. OSR 与普通编译正确区分。
5. Deoptimization 不会自动判定为性能故障。
6. Code Cache 使用率计算正确。
7. Class Identity 包含 ClassLoader 语义。
8. Safepoint 与 GC Pause 正确区分。
9. VM Operation 与 Safepoint 的关系正确。
10. JVM 内部线程 CPU 不会错误归入应用线程。
11. 事件缺失不会被解释为事件不存在。
12. 所有分析结论可以追溯到原始数据。

### 26.3 JVM 兼容性测试

重点验证：

- JDK 8。
- JDK 11。
- JDK 17。
- JDK 21。
- JDK 25。

并覆盖不同 HotSpot 发行版。

---

## 27. 版本演进

### V1.0

实现：

- JVM 内部事件标准化。
- JVM 内部线程分析。
- JIT 编译分析。
- 分层编译分析。
- 方法内联分析。
- OSR 分析。
- Deoptimization 分析。
- Code Cache 分析。
- 类加载与卸载分析。
- Safepoint 分析。
- VM Operation 分析。
- JVM 内部 CPU 分析。
- 跨域关联。

### V1.1

增强：

- 更完整的 JIT 编译历史重建。
- 更精确的内联树重建。
- Deoptimization 模式分析。
- Code Cache 分区分析。
- 类加载器生命周期分析。
- Safepoint 延迟分解。
- JVM 预热画像。

### V1.2

增强：

- JVM 内部 CPU 自动归因。
- 多版本 JVM 行为对比。
- 内部事件异常检测。
- 运行时机制性能差分。
- JVM 内部事件与 Trace 深度关联。

### V2.0

探索：

- JVM 内部行为预测。
- JIT 性能行为模型。
- 编译策略变化评估。
- JVM 运行机制自动诊断。
- 基于证据的 JVM 参数优化建议。

---

## 28. 最终架构决策

1. JVM 内部机制分析独立于 CPU、GC 和方法调用分析。
2. HotSpot 是首要支持目标，模型保持实现无关。
3. JVM 版本差异必须通过能力声明和适配器处理。
4. JIT 编译事件与方法执行事件分离。
5. 分层编译必须保留编译层级和状态迁移证据。
6. 方法内联必须保留逻辑调用关系。
7. OSR 与普通编译必须区分。
8. Deoptimization 必须记录具体原因和来源。
9. Code Cache 使用率不能单独用于判定异常。
10. 类身份必须包含 ClassLoader。
11. 类加载增长不能直接认定为 ClassLoader 泄漏。
12. 类卸载行为必须结合 ClassLoader 生命周期分析。
13. Safepoint 与 GC Pause 必须分离。
14. VM Operation 不必然要求全局 Safepoint。
15. Time To Safepoint 必须独立分析。
16. JVM 内部线程 CPU 与应用线程 CPU 分离。
17. JVM 预热状态必须通过观测数据判断。
18. 所有推断结果必须保留证据与置信度。
19. JVM 内部事件与请求延迟的时间重叠不等于因果关系。
20. 最终根因由 JPA-04-012 统一判定。

---

## 29. 本规范交付物

| 交付物 | 说明 |
|---|---|
| JVM Internal Event Model | JVM 内部事件模型 |
| Internal Thread Analyzer | JVM 内部线程分析器 |
| JIT Compilation Analyzer | JIT 编译分析器 |
| Tiered Compilation Analyzer | 分层编译分析器 |
| Inlining Analyzer | 方法内联分析器 |
| OSR Analyzer | OSR 分析器 |
| Deoptimization Analyzer | 反优化分析器 |
| Code Cache Analyzer | Code Cache 分析器 |
| Class Runtime Analyzer | 类加载与卸载分析器 |
| Safepoint Analyzer | Safepoint 分析器 |
| VM Operation Analyzer | VM Operation 分析器 |
| Warmup Analyzer | JVM 预热分析器 |
| Internal CPU Analyzer | JVM 内部 CPU 分析器 |
| Cross-domain Correlator | 跨域关联器 |
| JVM Internal Finding Engine | 内部异常发现引擎 |
| Compatibility Test Suite | JVM 版本兼容测试集 |

**规范结论：JPA-04-010 建立 JVM 内部运行机制的统一分析能力，使平台能够从应用方法和请求性能深入到 JIT 编译、代码缓存、类加载、反优化、Safepoint 和 VM Operation 等 JVM 内部行为，为 JVM 级性能诊断提供可追溯的事件证据。**