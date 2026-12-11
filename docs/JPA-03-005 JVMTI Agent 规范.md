# JPA-03-005 JVMTI Agent 规范

- **规范编号**：JPA-03-005
- **规范名称**：JVMTI Agent 规范
- **英文名称**：JVMTI Agent Specification
- **版本**：V1.0
- **状态**：初稿
- **所属系列**：JPA-03 采集与集成架构
- **适用产品**：Java Performance Intelligence Platform
- **核心技术**：Rust + C/C++ Native Agent + JVMTI
- **关联规范**：
  - JPA-02-001《JVM 性能分析领域本体规范》
  - JPA-02-002《JVM 实例与运行环境本体规范》
  - JPA-02-006《线程与锁本体规范》
  - JPA-02-007《类与方法本体规范》
  - JPA-02-009《JVM 事件本体规范》
  - JPA-02-010《性能诊断与证据本体规范》
  - JPA-03-001《JVM 数据采集总体规范》
  - JPA-03-004《Attach 与动态诊断规范》
  - JPA-03-006《CPU Profiler 集成规范》
  - JPA-03-010《运行时探针与字节码增强规范》
  - JPA-05-007《生产环境安全控制规范》

---

## 1. 概述

### 1.1 建设目的

建立统一的 JVMTI Agent 接入与运行规范，使平台能够在必要时通过 JVM Tool Interface 获取更底层的运行时观测数据。

JVMTI 是 JVM 提供的原生工具接口，可以让 Native Agent 在受控条件下访问 JVM 内部信息，并接收特定运行时事件。

本规范重点解决：

1. JVMTI Agent 的加载和初始化。
2. JVMTI 能力协商。
3. Agent 生命周期管理。
4. JVM 事件订阅与回调。
5. 线程和栈帧信息获取。
6. 类、方法及字节码元数据获取。
7. 对象和堆相关能力。
8. 线程状态、监视器和锁相关观测。
9. JNI 与 JVMTI 的边界。
10. Native Agent 的线程安全和内存管理。
11. 跨平台编译与发布。
12. Agent 的资源开销和生产环境保护。

### 1.2 产品定位

JVMTI Agent 是平台的深度运行时观测组件。

它不负责：

- 独立完成全部性能分析。
- 替代 JFR。
- 替代 JMX。
- 替代成熟 CPU Profiler。
- 替代 JVM 自身的 GC 日志系统。
- 提供不受限制的 JVM 内存修改能力。
- 保证所有 JVM 实现都支持相同功能。

### 1.3 技术定位

```mermaid
flowchart TB
    A[Performance Platform]
    B[Rust Diagnostic Core]
    C[Attach Bridge]
    D[JVMTI Native Agent]
    E[JVMTI Interface]
    F[JVM Runtime]
    G[Event Callback]
    H[Native Buffer]
    I[IPC Transport]
    J[Unified Data Model]

    A --> B
    B --> C
    C --> D
    D --> E
    E --> F
    F --> G
    G --> H
    H --> I
    I --> B
    B --> J
```

### 1.4 设计原则

| 原则 | 说明 |
|---|---|
| 能力最小化 | 只申请诊断任务真正需要的 JVMTI 能力 |
| 回调轻量化 | 回调中不执行复杂分析和阻塞操作 |
| JVM 安全优先 | 不允许 Native Agent 异常破坏目标 JVM |
| 资源可控 | 控制线程、内存、事件速率和数据量 |
| 生命周期明确 | Agent 初始化、运行、停止和异常状态可管理 |
| 能力可协商 | 不假设所有 JVMTI 能力均可获得 |
| 数据可追溯 | 所有观测结果保留来源和采集上下文 |
| 跨平台兼容 | 通过运行时能力检测适配不同 JVM |
| 默认低侵入 | 以观测为主，不主动改变目标程序行为 |

---

## 2. JVMTI 技术模型

### 2.1 JVMTI 定义

JVMTI（Java Virtual Machine Tool Interface）是 JVM 提供的原生工具接口。

JVMTI 允许 Agent：

- 查询 JVM 状态。
- 获取线程信息。
- 获取线程调用栈。
- 获取类和方法信息。
- 订阅运行时事件。
- 查询部分对象信息。
- 监测对象分配。
- 查询监视器相关信息。
- 在允许的条件下控制部分 JVM 行为。

JVMTI 通过 Native Agent 与 JVM 交互。

### 2.2 Agent 入口

JVMTI Agent 通常以动态链接库形式提供。

典型入口：

```c
JNIEXPORT jint JNICALL
Agent_OnLoad(
    JavaVM *vm,
    char *options,
    void *reserved
);
```

动态 Attach 场景通常使用：

```c
JNIEXPORT jint JNICALL
Agent_OnAttach(
    JavaVM *vm,
    char *options,
    void *reserved
);
```

Agent 卸载入口：

```c
JNIEXPORT void JNICALL
Agent_OnUnload(
    JavaVM *vm
);
```

具体调用时机和能力限制应以目标 JVM 的 JVMTI 实现为准。

### 2.3 启动加载与动态加载

| 类型 | 加载方式 | 典型场景 |
|---|---|---|
| Startup Agent | JVM 启动参数 | 长期运行时观测 |
| Dynamic Agent | Attach API | 临时诊断 |
| Embedded Agent | JVM 宿主集成 | 特定运行环境 |

启动参数示例：

```bash
java \
  -agentpath:/opt/jpa/lib/libjpa_agent.so \
  -jar application.jar
```

动态加载通过 Attach Bridge 执行。

### 2.4 JVMTI 与 JNI

JNI 和 JVMTI 是相关但不同的接口。

| 维度 | JNI | JVMTI |
|---|---|---|
| 主要目标 | Java 与 Native 互操作 | JVM 工具与诊断 |
| 典型用途 | 调用 Java 方法、访问对象 | 事件订阅、线程栈、类信息 |
| 接口主体 | JNIEnv | jvmtiEnv |
| 使用场景 | Native Library | Native Agent |
| 能力性质 | 应用互操作 | JVM 诊断与控制 |

Agent 可能同时使用 JNI 和 JVMTI，但必须分别管理两套接口的生命周期和线程约束。

---

## 3. Agent 总体架构

### 3.1 分层结构

```text
JVMTI Agent
├── Agent Entry
│   ├── Agent_OnLoad
│   ├── Agent_OnAttach
│   └── Agent_OnUnload
│
├── Runtime Manager
│   ├── JVM Context
│   ├── JVMTI Environment
│   └── Capability Manager
│
├── Event Manager
│   ├── Event Registration
│   ├── Event Callback
│   └── Event Filtering
│
├── Observation Modules
│   ├── Thread Observer
│   ├── Stack Observer
│   ├── Class Observer
│   ├── Method Observer
│   ├── Object Observer
│   ├── Monitor Observer
│   └── Runtime Observer
│
├── Data Pipeline
│   ├── Event Buffer
│   ├── Normalizer
│   ├── Sampling Controller
│   └── Transport
│
├── Safety Manager
│   ├── Resource Budget
│   ├── Callback Guard
│   ├── Backpressure
│   └── Shutdown Controller
│
└── Native Runtime
    ├── Thread Management
    ├── Memory Management
    ├── Synchronization
    └── Platform Adapter
```

### 3.2 模块边界

| 模块 | 职责 |
|---|---|
| Agent Entry | 接收 JVM 加载入口 |
| Runtime Manager | 管理 JVMTI 环境 |
| Capability Manager | 能力申请与检测 |
| Event Manager | 事件订阅和分发 |
| Observation Modules | 采集具体运行时信息 |
| Data Pipeline | 缓冲、标准化、传输 |
| Safety Manager | 控制资源和风险 |
| Native Runtime | 管理 Native 资源 |

### 3.3 组件隔离

Agent 内部应保持以下逻辑隔离：

- JVMTI 回调不能直接依赖 UI。
- JVMTI 回调不能直接写 SQLite。
- JVMTI 回调不能执行复杂的符号解析。
- JVMTI 回调不能同步等待 Rust Core 响应。
- Native Agent 不负责完整诊断报告生成。

---

## 4. JVMTI 能力协商

### 4.1 能力模型

JVMTI 的功能受能力集约束。

Agent 必须在初始化时查询和申请所需能力。

主要接口：

- GetPotentialCapabilities
- GetCapabilities
- AddCapabilities
- RelinquishCapabilities

具体能力是否可获得取决于 JVM 实现、当前运行状态、Agent 加载阶段和其他 Agent 的行为。

### 4.2 能力分类

| 能力领域 | 典型能力 | 用途 |
|---|---|---|
| 线程 | GetThreadInfo 等相关能力 | 线程诊断 |
| 栈帧 | GetStackTrace | 调用栈采集 |
| 类 | GetLoadedClasses | 类元数据 |
| 方法 | GetMethodName | 方法身份解析 |
| 字节码 | GetBytecodes | 方法字节码信息 |
| 对象 | GetObjectSize | 对象大小查询 |
| 分配 | VMObjectAlloc 事件能力 | 对象分配观测 |
| 监视器 | Monitor 相关能力 | 锁和监视器诊断 |
| 类生命周期 | ClassPrepare / ClassUnload | 类加载与卸载 |
| 方法生命周期 | CompiledMethodLoad / Unload | 编译代码观测 |

以上为能力领域分类，不意味着所有操作都需要相同的 JVMTI capability。

### 4.3 能力申请策略

禁止一次性申请所有可用能力。

应采用任务驱动方式：

```text
Diagnostic Task
    ↓
Required Capabilities
    ↓
Potential Capabilities
    ↓
Capability Negotiation
    ↓
Granted Capabilities
    ↓
Feature Activation
```

### 4.4 能力协商结果

每个能力应记录：

- Capability Name。
- Required。
- Available。
- Granted。
- Rejected Reason。
- Required Phase。
- Related Diagnostic Feature。
- Compatibility Information。

### 4.5 降级策略

能力缺失时应根据功能定义执行：

| 情况 | 处理 |
|---|---|
| 必需能力缺失 | 拒绝该诊断任务 |
| 可选能力缺失 | 降级执行 |
| 仅部分事件可用 | 标记部分采集 |
| 能力状态不确定 | 不假定能力已获得 |
| 运行中能力受限 | 停止依赖该能力的功能 |

诊断结果必须保留能力缺失信息。

---

## 5. JVMTI 生命周期与运行阶段

### 5.1 JVM 阶段

JVMTI 具有不同运行阶段。

典型阶段：

- ONLOAD。
- PRIMORDIAL。
- START。
- LIVE。
- DEAD。

并非所有 JVMTI 操作在所有阶段都允许。

### 5.2 生命周期模型

```mermaid
stateDiagram-v2
    [*] --> LOADING
    LOADING --> INITIALIZING
    INITIALIZING --> CAPABILITY_NEGOTIATION
    CAPABILITY_NEGOTIATION --> READY
    READY --> ACTIVE
    ACTIVE --> STOPPING
    STOPPING --> STOPPED
    ACTIVE --> DEGRADED
    DEGRADED --> STOPPING
    INITIALIZING --> FAILED
    ACTIVE --> FAILED
    STOPPED --> [*]
```

### 5.3 初始化流程

1. 接收 Agent 加载入口。
2. 获取 JavaVM。
3. 获取 JVMTI 环境。
4. 查询 JVM 阶段。
5. 查询潜在能力。
6. 申请任务需要的能力。
7. 注册必要回调。
8. 初始化 Native Runtime。
9. 初始化缓冲区。
10. 初始化传输通道。
11. 向平台报告 Agent 状态。

### 5.4 环境获取

典型代码：

```c
jvmtiEnv *jvmti = NULL;

jint result = (*vm)->GetEnv(
    vm,
    (void **)&jvmti,
    JVMTI_VERSION_1_2
);
```

实际使用时应检测目标 JVM 支持的 JVMTI 版本，并按兼容性策略选择可用版本。

不得将某个固定 JVMTI 版本视为所有 JVM 的强制支持条件。

### 5.5 多 JVMTI 环境

不同 Agent 可能使用不同 JVMTI 环境。

平台不得假设：

- 全 JVM 只有一个 Agent。
- 所有 Agent 能力互不影响。
- 所有事件回调都由平台独占。
- 不存在其他 Agent 修改运行时行为。

必须将多 Agent 环境视为常态兼容条件。

---

## 6. JVM 事件体系

### 6.1 事件模型

JVMTI 提供事件通知机制。

平台通过注册回调函数接收事件。

事件模型：

```text
JvmtiEvent
├── Event ID
├── JVM Instance ID
├── Event Type
├── Event Timestamp
├── Thread Identity
├── Event Payload
├── Source Agent
├── Capability Context
└── Data Quality
```

### 6.2 事件分类

| 分类 | 典型事件 | 用途 |
|---|---|---|
| JVM 生命周期 | VMInit、VMDeath | JVM 生命周期 |
| 线程生命周期 | ThreadStart、ThreadEnd | 线程状态 |
| 类生命周期 | ClassPrepare、ClassUnload | 类加载与卸载 |
| 方法执行 | MethodEntry、MethodExit | 方法执行观测 |
| 异常 | Exception、ExceptionCatch | 异常路径 |
| 对象分配 | VMObjectAlloc | 分配分析 |
| 监视器 | MonitorContendedEnter、MonitorContendedEntered | 锁竞争 |
| GC | GarbageCollectionStart、GarbageCollectionFinish | GC 事件 |
| 编译 | CompiledMethodLoad、CompiledMethodUnload | JIT 编译 |
| 资源 | ResourceExhausted | 资源异常 |

具体事件及可用性应按 JVMTI 版本和 JVM 实现进行检测。

### 6.3 事件订阅

每个诊断任务必须声明所需事件集合。

不得默认开启全部事件。

示例：

```text
Diagnostic Task: Lock Contention

Required Events:
- MonitorContendedEnter
- MonitorContendedEntered
- ThreadStart
- ThreadEnd

Optional:
- VMInit
- VMDeath
```

### 6.4 事件开关

事件订阅必须支持：

- 启用。
- 禁用。
- 任务级过滤。
- 线程级过滤。
- 事件类型过滤。
- 采集速率限制。

事件订阅变更必须记录操作审计。

### 6.5 MethodEntry / MethodExit

方法进入和退出事件具有潜在高开销。

平台必须：

- 默认关闭全局方法事件。
- 优先采用目标方法过滤。
- 控制事件速率。
- 控制回调处理时间。
- 对递归和高频方法进行限制。
- 提供自动停止机制。

不能把 MethodEntry / MethodExit 作为默认持续采集机制。

### 6.6 VMObjectAlloc

对象分配事件可用于分析对象分配行为。

但必须考虑：

- 事件触发频率。
- 对象数量。
- 对象类型解析开销。
- 线程关联。
- 采样和过滤策略。
- 回调内存分配开销。

该事件不能在没有开销预算的情况下长期全量开启。

### 6.7 GC 事件

JVMTI 提供部分 GC 相关事件，但不等于完整 GC 事件记录。

平台应优先结合：

- JFR。
- GC Log。
- JVMTI GC Events。

不同数据源应保留来源和时间精度，不得将不同粒度事件直接合并为同一事实。

---

## 7. 线程与栈帧观测

### 7.1 线程观测

JVMTI 可用于获取线程相关信息。

典型接口包括：

- GetAllThreads。
- GetThreadInfo。
- GetThreadState。
- GetThreadCpuTime。
- GetThreadCpuTimerInfo。
- SuspendThread。
- ResumeThread。

其中主动挂起线程的操作属于高风险能力，不应作为常规诊断方式。

### 7.2 线程身份

线程身份必须遵循 JPA-02-006。

至少保留：

- JVMInstance ID。
- JVMTI Thread Object Identity。
- Java Thread ID（适用时）。
- Native Thread ID（可获得时）。
- Thread Name。
- Thread Group。
- Thread Lifecycle。
- Thread Type。

不得将线程名称作为唯一标识。

### 7.3 虚拟线程

虚拟线程引入了逻辑线程和载体线程之间的动态关系。

平台必须区分：

- Virtual Thread。
- Platform Thread。
- Carrier Thread。
- Mount。
- Unmount。

JVMTI 对虚拟线程的可见性和相关行为受 JDK 版本及实现影响。

不能将平台线程模型直接扩展后就认为已经完整支持虚拟线程诊断。

应将虚拟线程支持作为单独能力声明，并在目标 JDK 上执行兼容性测试。

### 7.4 栈帧采集

典型接口：

- GetStackTrace。
- GetFrameCount。
- GetFrameLocation。
- GetMethodName。
- GetMethodDeclaringClass。

采集栈帧时必须保留：

- Thread Identity。
- Frame Depth。
- Method Identity。
- Location。
- Capture Timestamp。
- Stack Completeness。

### 7.5 栈帧语义

栈帧不是源码行的直接等价物。

可能存在：

- JIT 内联。
- Native 方法。
- JVM 内部帧。
- 反射调用。
- 动态代理。
- 异常路径。
- 无法解析的方法。
- 不完整栈。

不能将 JVMTI 获取的逻辑调用栈直接视为完整机器栈。

### 7.6 线程 CPU 时间

线程 CPU Time 与线程 Wall-clock Time 必须区分。

CPU Time 是线程消耗的 CPU 时间，不等于线程存在时间。

计时器是否可用、精度和开销必须通过 JVMTI 能力和环境检测确定。

---

## 8. 类与方法元数据观测

### 8.1 类信息

典型接口：

- GetLoadedClasses。
- GetClassSignature。
- GetClassStatus。
- GetClassLoader。
- GetClassMethods。
- GetClassFields。

类身份必须考虑 ClassLoader。

相同类名在不同 ClassLoader 下可能对应不同的 Class Definition。

### 8.2 方法信息

典型接口：

- GetMethodName。
- GetMethodDeclaringClass。
- GetMethodModifiers。
- GetMaxLocals。
- GetMaxStack。
- GetBytecodes。
- GetLineNumberTable。

方法身份必须包括：

- Class Identity。
- Method Name。
- JVM Descriptor。
- ClassLoader Identity。
- Definition Version。
- Bytecode Version（适用时）。

不能只使用方法名作为方法主键。

### 8.3 类加载事件

平台可通过 ClassPrepare、ClassUnload 等事件观测类生命周期。

但应注意：

- ClassPrepare 不等于首次加载的全部过程。
- 类卸载事件可能具有 JVM 实现差异。
- ClassLoader 对象自身也可能发生回收。
- 类数量变化不直接证明类加载器泄漏。

### 8.4 JIT 编译信息

通过相关 JVMTI 编译事件可以获取部分编译代码信息。

需要考虑：

- CompiledMethodLoad。
- CompiledMethodUnload。
- 动态代码地址。
- 编译代码生命周期。
- 方法内联。
- OSR。
- Deoptimization。

JVMTI 编译代码地址不能被当作稳定方法身份。

---

## 9. 对象与堆观测

### 9.1 对象能力

JVMTI 提供部分对象观测能力。

典型能力包括：

- GetObjectSize。
- IterateOverObjectsReachableFromObject。
- IterateOverReachableObjects。
- FollowReferences。
- IterateThroughHeap。
- GetObjectsWithTags。

实际使用受 JVMTI capability 和目标 JVM 支持条件约束。

### 9.2 对象身份

JVMTI 中的 jobject 不能直接作为跨时间、跨进程持久化对象 ID。

平台需要设计独立对象标识体系。

对象身份必须标明：

- JVMInstance。
- 观测会话。
- 对象标签或内部标识。
- 对象类型。
- 观测时间。
- 对象身份有效范围。

### 9.3 Object Tag

JVMTI 可通过对象 Tag 机制辅助跟踪对象。

但必须注意：

- Tag 属于目标 JVM 对象关联的诊断元数据。
- 不应与平台永久对象 ID 混淆。
- 需要控制 Tag 分配。
- 必须处理 Tag 冲突。
- 应在任务结束后按策略清理。
- 不能未经评估就对全部对象打标签。

### 9.4 Heap 遍历

Heap 遍历可能产生明显开销。

必须：

- 明确遍历范围。
- 设置时间预算。
- 设置对象数量上限。
- 控制回调工作量。
- 避免在回调中同步持久化。
- 支持中止。
- 记录未完成状态。

### 9.5 对象引用分析

对象引用分析应与 JPA-02-004《内存与对象引用本体规范》对齐。

JVMTI 获取的对象引用关系必须保留：

- 来源对象。
- 目标对象。
- 引用类型。
- 观测时间。
- 遍历策略。
- 数据完整性。

JVMTI 堆遍历结果不能自动等同于完整 Heap Dump。

### 9.6 内存泄漏判断

对象持续存在不等于内存泄漏。

必须结合：

- 多时间点对象数量。
- 对象生命周期。
- GC 后存活情况。
- 引用链。
- Dominator Tree。
- Retained Size。
- Heap Dump。
- 业务负载变化。

单次 JVMTI 堆观测不能直接证明内存泄漏。

---

## 10. 锁与监视器观测

### 10.1 观测能力

JVMTI 可用于获取部分监视器相关信息。

典型接口：

- GetOwnedMonitorInfo。
- GetCurrentContendedMonitor。
- GetObjectMonitorUsage。
- MonitorContendedEnter。
- MonitorContendedEntered。

### 10.2 锁类型边界

必须区分：

- Java Monitor。
- synchronized Monitor。
- ReentrantLock。
- AQS。
- 其他显式锁。
- Native Mutex。

JVMTI Monitor 相关接口不能覆盖全部 Java 显式锁语义。

### 10.3 锁竞争事件

MonitorContendedEnter 表示线程尝试进入竞争中的 Monitor。

MonitorContendedEntered 表示线程进入 Monitor。

平台可结合两个事件估算等待区间，但必须考虑：

- 事件丢失。
- 线程终止。
- 时间精度。
- 回调调度延迟。
- 线程身份变化。

### 10.4 死锁诊断

死锁判定必须建立在锁等待关系证据之上。

不能仅凭线程长时间 BLOCKED 就判定死锁。

对于 JVMTI 无法完整观测的显式锁，应报告观测边界。

---

## 11. JNI 与 Native 线程安全

### 11.1 JNI 环境

JNIEnv 是线程相关接口。

不能在一个线程中获得 JNIEnv 后，直接将其交给另一个线程使用。

Native Agent 自建线程如需访问 JNI，必须通过 JavaVM 获取对应线程的 JNIEnv，并遵守 Attach/Detach 规则。

### 11.2 JVMTI 环境

JVMTI 环境具有自身的线程和阶段约束。

每个 JVMTI 操作都必须检查：

- 当前 JVM 阶段。
- 当前线程状态。
- 所需能力。
- 操作允许条件。
- 错误返回值。

### 11.3 回调线程

JVMTI 回调可能发生在 JVM 管理的执行线程上下文中。

回调中禁止：

- 执行阻塞网络请求。
- 写入大型文件。
- 等待 Rust Core 响应。
- 执行复杂对象图分析。
- 长时间持有 Native Mutex。
- 进行不可控的内存分配。
- 调用未经验证的复杂 JNI 代码。

### 11.4 回调轻量化

推荐处理方式：

```text
JVMTI Callback
    ↓
Extract Minimal Fields
    ↓
Write Bounded Buffer
    ↓
Return Immediately
    ↓
Native Worker
    ↓
Normalize and Batch
    ↓
IPC Transport
```

### 11.5 JNI 全局引用

如需长期保存 Java 对象引用，必须正确管理：

- Local Reference。
- Global Reference。
- Weak Global Reference。

所有长期引用必须有明确释放路径，防止对象和 ClassLoader 被意外保留。

---

## 12. 事件缓冲与数据传输

### 12.1 缓冲模型

建议采用有界缓冲区：

```text
JVMTI Callback
    ↓
Event Encoder
    ↓
Bounded Ring Buffer
    ↓
Native Worker
    ↓
Batch Serializer
    ↓
IPC Transport
    ↓
Rust Core
```

### 12.2 缓冲策略

必须支持：

- 固定容量。
- 事件批量写入。
- 背压。
- 丢弃策略。
- 采样降级。
- 任务取消。
- 缓冲区健康监测。

### 12.3 数据丢失

发生缓冲区溢出时，不得静默丢弃。

必须记录：

- Dropped Event Count。
- Dropped Event Types。
- Drop Interval。
- Buffer Capacity。
- Overflow Policy。

### 12.4 传输方式

可选：

| 方式 | 使用场景 |
|---|---|
| Named Pipe | 本机进程通信 |
| Unix Domain Socket | Unix 系统 |
| TCP Loopback | 跨平台本地通信 |
| Shared Memory | 高吞吐数据 |
| File Spool | 故障恢复和离线传输 |

V1.0 建议优先采用本地 IPC，避免过早引入复杂共享内存协议。

### 12.5 IPC 安全

必须：

- 绑定本机通信端点。
- 校验客户端身份。
- 使用随机会话标识。
- 限制数据长度。
- 验证消息版本。
- 防止重放和伪造。
- 限制 IPC 文件权限。

---

## 13. 采集开销与安全控制

### 13.1 风险等级

| 操作 | 风险建议 |
|---|---|
| 读取基础线程信息 | O1 |
| 读取少量线程栈 | O1-O2 |
| 周期性线程栈采样 | O2 |
| 类加载事件 | O1-O2 |
| JIT 编译事件 | O1-O2 |
| 监视器竞争事件 | O2-O3 |
| 方法进入/退出 | O3-O4 |
| 全量对象分配事件 | O3-O4 |
| 全堆遍历 | O4 |
| 大规模对象引用遍历 | O4 |
| 线程挂起 | O4 |

具体开销等级必须在目标 JVM 和运行负载下测量。

### 13.2 生产环境策略

生产环境默认：

- 不启用全局 MethodEntry。
- 不启用全局 MethodExit。
- 不持续全量跟踪对象分配。
- 不持续执行全堆遍历。
- 不默认挂起线程。
- 不执行对象修改。
- 不执行任意字节码重定义。

### 13.3 保护机制

必须支持：

- 最大采集时长。
- 最大事件速率。
- 最大内存缓冲区。
- 最大 Native Worker 数量。
- 最大 IPC 数据量。
- CPU 开销阈值。
- 异常停止。
- 任务超时。
- 用户取消。

### 13.4 故障隔离

Native Agent 运行在目标 JVM 进程内部。

因此，Native Agent 的内存访问错误、非法指针和未定义行为可能直接导致 JVM 崩溃。

必须将此风险视为最高等级的工程风险。

工程要求：

- 使用严格内存管理。
- 避免裸指针跨模块传递。
- 对外部数据进行长度校验。
- 限制回调中的操作。
- 建立 Native Sanitizer 测试。
- 使用独立测试 JVM 验证。
- 建立 Agent 故障复现和转储机制。

---

## 14. Native Agent 与 Rust 的实现边界

### 14.1 技术决策

V1.0 不建议直接使用 Rust 实现全部 JVMTI Agent。

主要原因：

- JVMTI 是 C ABI 接口。
- JNI 类型和生命周期管理复杂。
- Native 回调安全要求高。
- 不同 JVM 和平台兼容性需要严格验证。
- Rust 与 JVM 运行时交互需要额外 FFI 安全层。

建议采用：

**Rust Core + 极薄 C/C++ JVMTI Agent + 本地 IPC。**

### 14.2 分工

| 模块 | 技术 | 职责 |
|---|---|---|
| Diagnostic Core | Rust | 任务、策略、分析和存储 |
| Agent Loader | Java | Attach 和加载管理 |
| JVMTI Adapter | C/C++ | JVMTI ABI 封装 |
| Native Buffer | C/C++ | 回调数据缓冲 |
| Data Transport | C/C++ | IPC |
| Analysis Engine | Rust | 标准化和分析 |

### 14.3 Rust 侧模块

```text
jpa-jvmti
├── agent-artifact
├── agent-manager
├── capability-model
├── event-schema
├── event-ingestion
├── session-manager
├── ipc-client
├── resource-controller
└── diagnostic-integration
```

### 14.4 Native 侧模块

```text
jpa-jvmti-native
├── agent-entry
├── jvmti-runtime
├── capability-manager
├── event-manager
├── callback-dispatcher
├── thread-observer
├── stack-observer
├── class-observer
├── method-observer
├── object-observer
├── monitor-observer
├── event-buffer
├── ipc-transport
└── shutdown-manager
```

### 14.5 FFI 约束

Rust 与 Native Agent 之间优先采用 IPC，而不是复杂的跨语言内存共享。

如果未来需要共享内存，必须独立定义：

- 内存布局。
- 对齐。
- 原子操作。
- 内存屏障。
- 生命周期。
- 版本兼容。
- 崩溃恢复。

不得直接共享 Rust 内部复杂对象。

---

## 15. 跨平台构建与发布

### 15.1 平台矩阵

| 平台 | Agent 类型 | 目标 |
|---|---|---|
| Linux x86_64 | .so | P0 |
| Linux aarch64 | .so | P1 |
| macOS arm64 | .dylib | P1 |
| macOS x86_64 | .dylib | P2 |
| Windows x86_64 | .dll | P0 |
| Windows arm64 | .dll | 后续评估 |

### 15.2 架构兼容

Native Agent 必须与目标 JVM 进程架构兼容。

例如：

- x86_64 Agent 不能直接加载到 aarch64 JVM。
- 32 位 Agent 不能直接加载到 64 位 JVM。
- 不同操作系统的动态库不能交叉使用。

### 15.3 JDK 兼容

构建时应使用明确的 JNI/JVMTI 头文件版本。

发布时应声明：

- Agent Build Version。
- JVMTI Header Version。
- Supported JVM Implementations。
- Supported Operating Systems。
- Supported CPU Architectures。
- Tested JDK Versions。

### 15.4 制品管理

每个 Agent 制品必须具备：

- 唯一版本号。
- 平台标识。
- CPU 架构。
- SHA-256。
- 签名信息。
- 构建信息。
- 兼容性声明。
- 安全策略版本。

### 15.5 加载路径

Agent 动态库应使用受控目录。

禁止从不可信目录加载 Agent。

临时文件应具有明确权限，并在使用结束后按策略清理。

---

## 16. 统一数据模型映射

### 16.1 数据类型

| JVMTI 数据 | 统一领域概念 |
|---|---|
| jthread | Thread |
| jclass | Class Identity |
| jmethodID | Method Identity |
| jlocation | Code Location |
| jvmtiFrameInfo | Stack Frame |
| VMObjectAlloc | Allocation Event |
| Monitor Event | Lock Contention Event |
| ClassPrepare | Class Lifecycle Event |
| ClassUnload | Class Lifecycle Event |
| CompiledMethodLoad | JIT Compilation Event |
| VMInit | JVM Lifecycle Event |
| VMDeath | JVM Lifecycle Event |

### 16.2 数据标准化

所有数据必须经过统一标准化：

```text
Raw JVMTI Event
    ↓
Native Event Envelope
    ↓
IPC Message
    ↓
Rust Ingestion
    ↓
Identity Resolution
    ↓
Time Normalization
    ↓
Quality Assessment
    ↓
Unified Performance Model
```

### 16.3 数据来源

每条数据必须记录：

- JVMInstance ID。
- Agent ID。
- Agent Version。
- JVMTI Version。
- Event Type。
- Event Source。
- Capture Timestamp。
- Thread Identity（适用时）。
- Capability Set。
- Sampling Policy。
- Quality Metadata。

### 16.4 数据质量

质量状态包括：

- COMPLETE。
- PARTIAL。
- DROPPED。
- TRUNCATED。
- UNRESOLVED。
- UNSUPPORTED。
- UNKNOWN。

不能因为数据已经成功传输，就认定采集完整。

---

## 17. 时间语义

### 17.1 时间来源

Agent 必须区分：

- JVM 时间。
- Native 单调时钟。
- Rust Core 接收时间。
- 事件发生时间。
- 事件处理时间。
- IPC 接收时间。

### 17.2 时间戳

每条事件应至少包含：

```text
event_timestamp
callback_timestamp
ingestion_timestamp
clock_source
clock_resolution
```

如果无法精确获得事件发生时间，应明确记录实际使用的时间来源。

### 17.3 时间关联

JVMTI 事件与 JFR、JMX、Trace 等数据关联时，必须考虑：

- 时钟偏移。
- 事件延迟。
- 采集延迟。
- 采样精度。
- 缓冲区积压。

时间重叠不能直接证明因果关系。

时间关联算法统一由 JPA-02-011《时间与关联语义规范》定义。

---

## 18. 异常与恢复

### 18.1 异常类型

- JVMTI_NOT_AVAILABLE。
- JVMTI_CAPABILITY_DENIED。
- JVMTI_PHASE_ERROR。
- CALLBACK_FAILURE。
- BUFFER_OVERFLOW。
- IPC_FAILURE。
- AGENT_INITIALIZATION_FAILED。
- AGENT_SHUTDOWN_FAILED。
- TARGET_JVM_EXITED。
- NATIVE_RESOURCE_EXHAUSTED。

### 18.2 异常处理原则

- 不允许无限重试。
- 不允许回调中进行阻塞重试。
- 不允许忽略缓冲区溢出。
- 不允许隐藏能力缺失。
- 不允许异常情况下继续执行高风险操作。
- 不允许在 JVM 已退出后继续访问 JVMTI 环境。

### 18.3 降级机制

| 故障 | 降级 |
|---|---|
| 部分能力不可用 | 关闭对应诊断能力 |
| IPC 暂时失败 | 有界缓冲或停止采集 |
| 缓冲区溢出 | 采样降级并记录丢失 |
| Agent 状态异常 | 停止新事件订阅 |
| Native 资源不足 | 关闭高开销功能 |
| JVM 退出 | 结束 Agent 会话 |

### 18.4 恢复限制

JVMTI Agent 发生严重 Native 异常时，不能保证在目标 JVM 内安全恢复。

必要时应终止诊断会话，并要求用户重新建立诊断连接。

---

## 19. 测试与验证

### 19.1 基础功能测试

- Agent_OnLoad。
- Agent_OnAttach。
- Agent_OnUnload。
- JVMTI 环境获取。
- Capability 查询。
- Capability 申请。
- Event Callback 注册。
- Event Callback 注销。

### 19.2 事件测试

- VMInit。
- VMDeath。
- ThreadStart。
- ThreadEnd。
- ClassPrepare。
- ClassUnload。
- MethodEntry。
- MethodExit。
- VMObjectAlloc。
- MonitorContendedEnter。
- MonitorContendedEntered。
- CompiledMethodLoad。
- CompiledMethodUnload。

### 19.3 数据正确性测试

- 线程身份关联。
- 方法身份解析。
- ClassLoader 区分。
- 栈帧位置。
- 对象类型识别。
- 事件时间戳。
- 事件丢失计数。
- 数据完整性。

### 19.4 稳定性测试

- 长时间运行。
- 高事件频率。
- 缓冲区溢出。
- IPC 中断。
- Agent 停止。
- JVM 正常退出。
- JVM 异常退出。
- 多 Agent 并存。
- 其他 Agent 修改能力。

### 19.5 性能测试

至少测量：

- 空 Agent 基础开销。
- 单事件订阅开销。
- 多事件订阅开销。
- MethodEntry/MethodExit 开销。
- VMObjectAlloc 开销。
- Thread Sampling 开销。
- Native Buffer 开销。
- IPC 吞吐。
- Native Memory 占用。
- Agent 线程 CPU 消耗。

### 19.6 安全测试

- 恶意参数。
- 非法内存长度。
- 缓冲区越界。
- 并发回调。
- Native 内存泄漏。
- JNI 引用泄漏。
- IPC 伪造。
- Agent 制品篡改。
- 非授权动态加载。

### 19.7 验收标准

1. 支持标准 JVMTI Agent 生命周期。
2. 支持 JVMTI 能力协商。
3. 支持按任务注册和注销事件。
4. 支持线程和栈帧观测。
5. 支持类和方法元数据获取。
6. 支持对象与监视器相关观测能力。
7. 支持有界缓冲区。
8. 支持数据丢失检测。
9. 支持 Rust Core IPC。
10. 支持 Agent 健康状态。
11. 支持 Agent 资源预算。
12. 支持多 JVM 版本兼容性测试。
13. 支持多 Agent 共存测试。
14. 不允许默认全量开启高开销事件。
15. 不将 JVMTI 事件等同完整 JVM 事件记录。
16. 不将 Native Agent 崩溃视为可无条件恢复的普通任务异常。

---

## 20. 与其他规范的关系

| 规范 | 关系 |
|---|---|
| JPA-03-001 | 统一采集架构 |
| JPA-03-003 | JFR 事件采集 |
| JPA-03-004 | Attach 与动态 Agent 加载 |
| JPA-03-006 | CPU Profiler 集成 |
| JPA-03-010 | 动态探针和字节码增强 |
| JPA-04-001 | 统一事件处理引擎 |
| JPA-04-002 | CPU Profile 分析 |
| JPA-04-004 | 内存对象图分析 |
| JPA-04-007 | 线程与锁分析 |
| JPA-04-008 | 方法调用分析 |
| JPA-05-007 | 生产环境安全控制 |
| JPA-07-001 | Rust 总体技术架构 |
| JPA-07-003 | 采集适配器技术规范 |

---

## 21. 版本演进

### V1.0

- JVMTI Agent 基础框架。
- 能力协商。
- 事件订阅。
- 线程与栈帧观测。
- 类与方法元数据。
- 基础监视器事件。
- Native Buffer。
- IPC。
- 资源控制。

### V1.1

- 对象分配事件增强。
- 对象引用观测。
- JIT 编译事件增强。
- 虚拟线程兼容性增强。
- Agent 健康监控。
- 多 Agent 协调。

### V1.2

- 事件过滤规则增强。
- 低开销持续观测。
- 动态诊断能力协商。
- Native Agent 自适应资源控制。

### V2.0

- 多 JVM 分布式诊断。
- 高级运行时事件关联。
- 更完整的 JVM 内部状态观测。
- 智能诊断触发机制。

---

## 22. 规范总结

本规范确定以下技术决策：

1. JVMTI 是平台的深度 JVM 运行时观测接口。
2. V1.0 采用 Rust Core + C/C++ Native Agent。
3. Java Attach Bridge 负责动态加载和管理。
4. JVMTI 能力必须按诊断任务申请。
5. 事件订阅必须按需启用。
6. 回调必须轻量、非阻塞和可控。
7. Native Agent 不直接执行复杂分析。
8. Native Agent 与 Rust Core 通过版本化 IPC 通信。
9. 对象、线程、方法和类身份必须遵循统一领域模型。
10. Native Agent 必须具备资源预算和故障保护。
11. 不能将 JVMTI 事件视为完整事件记录。
12. 不能将 Native Agent 视为可无风险运行的外部进程。

**本规范为平台提供了深入 JVM 内部运行时的技术能力，同时明确了 Native Agent 的安全边界、能力边界和性能成本。**