# JPA-03-003 JFR 采集规范

- **规范编号**：JPA-03-003
- **规范名称**：JFR 采集规范
- **英文名称**：Java Flight Recorder Collection Specification
- **版本**：V1.0
- **状态**：初稿
- **所属系列**：JPA-03 采集与集成架构
- **适用产品**：Java Performance Intelligence Platform
- **技术基线**：Rust + Java JFR Bridge
- **核心目标**：建立统一、低开销、可控、可追溯的 JFR 采集与解析能力

## 1. 概述

### 1.1 建设目的

Java Flight Recorder（JFR）是 JVM 提供的低开销运行时事件记录机制，可以持续或按需记录 JVM、操作系统和应用程序运行过程中的事件。

本平台通过 JFR 获取比 JMX 更细粒度的运行时观测数据，为 JVM 性能分析、运行时诊断和性能根因分析提供事件依据。

重点覆盖：

1. JVM 生命周期事件。
2. CPU 与线程调度相关事件。
3. 方法采样与执行热点。
4. GC 与内存管理事件。
5. 对象分配事件。
6. 锁竞争和线程阻塞事件。
7. 类加载与类卸载事件。
8. JIT 编译与反优化事件。
9. Safepoint 与 JVM 内部事件。
10. Socket、文件 I/O 等运行时事件。
11. 应用自定义 JFR 事件。
12. 事件时间线和跨数据源关联。

### 1.2 JFR 的产品定位

JFR 是平台的核心事件采集器，但不是唯一数据源。

| 数据源 | 核心用途 |
|---|---|
| JMX | JVM 管理指标与运行状态 |
| JFR | JVM 运行时事件与时间线 |
| CPU Profiler | 专项 CPU / Wall-clock Profiling |
| GC Log | GC 详细日志与暂停信息 |
| HPROF | Heap Dump 与对象引用快照 |
| JVMTI | 更底层 JVM 运行时观测 |
| OpenTelemetry | 分布式 Trace 与应用遥测 |

JFR 与其他数据源应协同工作，不应相互替代。

### 1.3 设计原则

| 原则 | 说明 |
|---|---|
| 官方机制优先 | 优先采用标准 JFR API 和受支持的 JFR 文件格式 |
| 低开销 | 默认使用经过评估的事件配置 |
| 按需增强 | 高开销事件必须显式启用 |
| 事件语义保留 | 不因统一模型转换而丢失原始事件含义 |
| 原始数据可追溯 | 保留原始 JFR 文件和事件来源 |
| 时间精度明确 | 保留时间戳、持续时间、时钟信息和精度 |
| 版本兼容 | 对 JDK 版本及事件类型进行能力检测 |
| 安全可控 | 在线录制、动态配置和数据导出受权限控制 |
| 统一分析 | 事件进入统一事件处理与分析引擎 |

### 1.4 非目标

JFR 采集器不负责：

- 实现 JVM 自身事件生成机制。
- 重新实现完整 JVM Profiling 技术。
- 直接修改目标 JVM 字节码。
- 生成 Heap Dump。
- 完全替代 GC Log。
- 保证所有 JVM 实现均提供相同事件。
- 将 JFR 事件直接解释为确定的性能根因。

---

## 2. JFR 技术模型

### 2.1 JFR 架构

JFR 主要由事件定义、事件生成、Recording、Chunk 文件和读取 API 构成。

```mermaid
flowchart TB
    A[JVM Runtime]
    B[JFR Event Producers]
    C[JFR Recording Engine]
    D[Recording Configuration]
    E[Recording Data]
    F[JFR Chunk]
    G[JFR File]
    H[JFR Reader]
    I[Platform Event Pipeline]

    A --> B
    B --> C
    D --> C
    C --> E
    E --> F
    F --> G
    G --> H
    H --> I
```

### 2.2 核心概念

| 概念 | 说明 |
|---|---|
| JFREvent | JFR 事件 |
| EventType | 事件类型及元数据 |
| EventField | 事件字段 |
| EventSetting | 事件配置 |
| Recording | 一次录制实例 |
| RecordingConfiguration | 录制配置 |
| RecordingState | 录制状态 |
| RecordingDestination | 录制输出目标 |
| RecordingStream | 连续事件流读取接口 |
| EventStream | JFR 事件流 |
| Chunk | JFR 文件内部数据块 |
| JFRFile | JFR 文件 |
| JFRMetadata | 事件和类型元数据 |
| JFRCheckpoint | 类型及相关元数据检查点 |
| EventConsumer | 事件消费端 |

### 2.3 JFR 实现边界

JFR 的标准 Java API 主要由：

```text
jdk.jfr
jdk.management.jfr
jdk.jfr.consumer
```

等模块提供。

其中：

- `jdk.jfr` 提供事件定义、Recording 和配置等 API。
- `jdk.management.jfr` 提供与 JVM 管理接口相关的录制管理能力。
- `jdk.jfr.consumer` 提供 JFR 事件读取能力。

具体 API 可用性受 JDK 版本、模块配置和 JVM 实现影响。

JFR 文件的内部编码和 Chunk 结构不应被视为可随意依赖的稳定公共实现细节。

本平台应优先通过官方 JFR API 读取事件，不以自研二进制解析器作为 V1.0 的唯一读取方案。

---

## 3. JFR 采集模式

### 3.1 模式分类

平台支持以下采集模式：

| 模式 | 说明 |
|---|---|
| Online Recording | 对运行中的 JVM 执行录制 |
| Continuous Recording | 持续记录运行时事件 |
| Timed Recording | 在指定时间窗口内录制 |
| On-demand Recording | 用户按需触发 |
| Triggered Recording | 根据事件或阈值触发 |
| Offline Analysis | 分析已有 JFR 文件 |
| Remote Recording Management | 通过远程管理能力控制录制 |

### 3.2 在线采集

在线采集必须满足：

1. 目标 JVM 已识别。
2. JVM 具备 JFR 能力。
3. 采集权限已验证。
4. Recording 配置已经过验证。
5. 资源预算已经确定。
6. 录制目标和文件存储策略已确定。

### 3.3 离线采集

离线分析支持：

- 用户导入 `.jfr` 文件。
- CLI 指定 JFR 文件。
- Agent Skill 接收授权的文件路径。
- 自动分析已有 Recording。
- 多文件合并分析。

离线分析不得假设文件来自当前在线 JVM。

必须区分：

- Recording 创建时间。
- Recording 开始时间。
- Recording 结束时间。
- 文件生成时间。
- 文件导入时间。
- 文件分析时间。

### 3.4 多 Recording 管理

同一 JVM 可能存在多个 Recording。

平台必须管理：

- Recording ID。
- Recording Name。
- JVM Instance ID。
- Recording Owner。
- Recording Configuration。
- Recording State。
- Start Time。
- Stop Time。
- Destination。
- Data Size。

不同 Recording 的事件可能存在重叠时间范围。

重叠事件不能直接重复计入同一个聚合指标，必须保留 Recording 身份并执行去重或来源隔离策略。

---

## 4. Recording 生命周期

### 4.1 状态定义

```mermaid
stateDiagram-v2
    [*] --> CREATED
    CREATED --> CONFIGURED
    CONFIGURED --> RUNNING
    RUNNING --> STOPPED
    RUNNING --> CLOSED
    STOPPED --> DUMPED
    STOPPED --> CLOSED
    DUMPED --> CLOSED
    CREATED --> FAILED
    CONFIGURED --> FAILED
    RUNNING --> FAILED
    FAILED --> CLOSED
```

状态定义：

| 状态 | 说明 |
|---|---|
| CREATED | 已创建 |
| CONFIGURED | 已完成配置 |
| RUNNING | 正在录制 |
| STOPPED | 已停止录制 |
| DUMPED | 已导出文件 |
| FAILED | 录制失败 |
| CLOSED | 已关闭 |

状态必须记录状态变更时间和操作来源。

### 4.2 生命周期操作

支持：

- Create Recording。
- Configure Recording。
- Start Recording。
- Stop Recording。
- Dump Recording。
- Close Recording。
- Get Recording Status。
- Get Recording Metadata。

### 4.3 操作约束

以下操作可能影响 JVM 运行状态或资源消耗：

- 启动高事件量 Recording。
- 开启高频 Stack Trace 事件。
- 开启高频对象分配事件。
- 开启高频锁竞争事件。
- 延长 Recording 时长。
- 持续输出大规模事件文件。

必须受 JPA-05 运行时诊断和安全规范约束。

### 4.4 自动结束

支持：

- 按持续时间结束。
- 按文件大小结束。
- 按事件数量结束。
- 按资源预算结束。
- 用户主动结束。
- JVM 退出时结束。

自动结束策略应明确记录触发原因。

---

## 5. JFR 事件体系

### 5.1 事件分类

平台按业务语义组织 JFR 事件，而不直接以某个 JDK 版本的事件名称作为永久业务模型。

主要类别：

```text
JFR Event
├── JVM Lifecycle
├── CPU and Execution
├── Thread
├── Lock and Synchronization
├── Memory
├── Garbage Collection
├── Class Loading
├── JIT Compilation
├── Safepoint and VM Operation
├── I/O and Network
├── Exception
├── Application Event
└── Other Runtime Event
```

### 5.2 JVM 生命周期事件

关注：

- JVM Information。
- JVM Start。
- JVM Shutdown。
- JVM System Properties（受控采集）。
- JVM Flags（受控采集）。
- Runtime Configuration。

用于识别 JVM 环境和运行生命周期。

### 5.3 CPU 与执行事件

重点关注：

- Execution Sample。
- Native Method Sample。
- Thread CPU Load。
- Thread Allocation Statistics。
- 其他版本支持的执行采样事件。

具体事件名称、支持状态和字段定义必须通过目标 JVM 的 EventType 元数据获取。

### 5.4 线程事件

关注：

- Thread Start。
- Thread End。
- Thread Park。
- Thread Sleep。
- Thread State。
- Thread CPU Load。
- Virtual Thread 相关事件（当目标 JVM 支持时）。

线程事件应与 JPA-02-006 的线程本体关联。

### 5.5 锁与同步事件

关注：

- Java Monitor Enter。
- Java Monitor Wait。
- Thread Park。
- 相关锁竞争事件。

需要区分：

- Monitor 进入等待。
- Monitor 等待通知。
- 显式锁等待。
- Park。
- 线程阻塞。
- 线程调度延迟。

事件名称和具体语义必须以对应 JDK 版本的事件定义为准。

不能将所有 Thread Park 事件解释为锁竞争。

### 5.6 内存事件

关注：

- Object Allocation Sample。
- Object Allocation in New TLAB。
- Object Allocation Outside TLAB。
- Thread Allocation Statistics。
- Old Object Sample。
- GC Heap Summary。
- Heap Configuration。
- 其他内存管理事件。

需要明确：

- 采样分配事件不等于所有对象分配记录。
- 分配样本不能直接作为精确对象分配次数。
- 采样权重和分配估算方法必须保留。
- Old Object Sample 是特定机制下的对象观测，不是完整 Heap Dump。

### 5.7 GC 事件

关注：

- Garbage Collection。
- GC Phase。
- GC Heap Summary。
- GC Configuration。
- GC Reference Processing。
- GC Root Scanning。
- GC Evacuation。
- GC Pause。
- 其他 Collector 相关事件。

事件可用于构建 GC 时间线。

必须避免将所有 GC Phase 的持续时间简单相加后当作总暂停时间。

并发阶段、嵌套阶段和并行阶段可能存在重叠。

### 5.8 类加载事件

关注：

- Class Load。
- Class Unload。
- Class Define。
- Class Loader Statistics。
- 相关类加载器事件。

类加载事件应与 JPA-02-007 的 Class Identity 和 ClassLoader 语义关联。

不能只使用类名作为跨 ClassLoader 的唯一身份。

### 5.9 JIT 编译事件

关注：

- Compilation。
- Compiler Phase。
- Compilation Failure。
- Deoptimization。
- Code Cache。
- 相关编译器事件。

用于分析：

- 编译耗时。
- 编译线程活动。
- 热点方法编译。
- 编译失败。
- Deoptimization。
- Code Cache 使用情况。

必须区分 Java 方法、JIT 编译任务和最终生成的机器码。

### 5.10 Safepoint 与 VM Operation

关注：

- Safepoint Begin。
- Safepoint State Synchronization。
- Safepoint Cleanup。
- VM Operation。
- 其他相关事件。

必须区分：

- Safepoint 到达时间。
- Safepoint 同步时间。
- Safepoint 停顿时间。
- VM Operation 执行时间。
- GC 暂停时间。

Safepoint 不等于 GC Pause。

VM Operation 也不必然导致全局停顿。

### 5.11 I/O 事件

关注：

- Socket Read。
- Socket Write。
- File Read。
- File Write。
- 其他受支持 I/O 事件。

I/O 事件可用于定位等待和 I/O 延迟，但必须区分：

- 调用持续时间。
- 实际数据传输时间。
- 网络端到端延迟。
- 应用业务请求耗时。

JFR I/O 事件不应被直接解释为完整业务调用链。

### 5.12 异常事件

关注：

- Java Exception Throw。
- Java Error Throw。
- 其他异常相关事件。

异常事件可能具有较高采集开销。

默认配置应避免对高频异常执行不必要的完整栈追踪。

---

## 6. Event Type 元数据管理

### 6.1 元数据结构

每个 EventType 应记录：

- Event Type ID。
- Event Name。
- Event Label。
- Event Description。
- Event Category。
- Event Fields。
- Field Types。
- Field Descriptions。
- Stack Trace Support。
- Threshold Support。
- Period Support。
- Event Setting。
- JVM Version。
- JVM Vendor。

### 6.2 运行时发现

采集器必须通过 JFR API 查询当前 JVM 支持的 EventType。

不能依赖静态事件列表认定目标 JVM 一定支持某个事件。

### 6.3 事件元数据版本化

同名事件在不同 JDK 版本之间可能出现：

- 字段新增。
- 字段删除。
- 字段类型变化。
- 字段语义变化。
- 事件默认设置变化。

因此必须保留：

```text
JVM Vendor
JDK Version
JFR Event Name
Event Metadata Fingerprint
Metadata Version
```

### 6.4 未知事件

未知事件不得直接丢弃。

至少保留：

- Event Name。
- Event Fields。
- 原始字段类型。
- 原始值。
- Event Timestamp。
- Recording ID。
- Metadata Reference。

未知事件进入通用事件存储，不强制映射到已有业务事件。

---

## 7. Recording Configuration

### 7.1 配置结构

Recording 配置包括：

- Enabled Events。
- Disabled Events。
- Event Threshold。
- Event Period。
- Stack Trace Setting。
- Event Filters。
- Recording Duration。
- Maximum Size。
- Maximum Age。
- Destination。
- Disk Budget。
- Memory Budget。

### 7.2 配置模板

平台应提供：

| 配置模板 | 目标 |
|---|---|
| Default | 基础 JVM 运行观测 |
| Low Overhead | 生产环境低开销观测 |
| CPU Analysis | CPU 热点分析 |
| Memory Analysis | 对象分配与内存分析 |
| GC Analysis | GC 时间线分析 |
| Thread Analysis | 线程与锁分析 |
| JVM Internals | JIT、Safepoint 等内部机制分析 |
| Full Diagnostic | 多领域联合诊断 |

模板是初始配置，不代表对所有 JVM 和业务场景具有相同开销。

### 7.3 配置分级

建议采用：

| 级别 | 说明 |
|---|---|
| O0 | 不采集 |
| O1 | 低开销基础事件 |
| O2 | 常规性能分析事件 |
| O3 | 增强型诊断事件 |
| O4 | 高开销或高数据量事件 |

O4 必须显式授权。

### 7.4 事件配置原则

1. 优先启用必要事件。
2. 避免默认开启所有事件。
3. 高频事件必须配置采样周期或阈值。
4. 栈追踪必须评估开销。
5. 对象分配事件必须明确采样语义。
6. Recording 必须配置最大时长或资源上限。
7. 生产环境采用受控模板。

### 7.5 配置变更

配置变更必须记录：

- 原始配置。
- 新配置。
- 操作人。
- 变更时间。
- 变更原因。
- 授权记录。
- 生效时间。

不能静默改变用户已经启动的 Recording 配置。

---

## 8. 在线 JFR 采集

### 8.1 接入方式

在线 JFR 采集优先使用标准 JFR API 或受支持的 JVM 管理接口。

可采用：

- Java Bridge 内嵌 JFR API。
- 受支持的 JMX JFR 管理接口。
- JDK 提供的标准管理能力。
- 其他经验证的官方接口。

不同接口的适用范围必须通过兼容性检测确认。

### 8.2 Java Bridge 职责

Java Bridge 负责：

- JFR 能力检测。
- Recording 创建。
- Recording 配置。
- Recording 启停。
- Recording 导出。
- Recording 状态查询。
- RecordingStream 事件接收。
- JFR API 版本适配。
- 错误和状态转换。

Rust 负责统一调度、持久化和分析。

### 8.3 RecordingStream

对于支持 `jdk.jfr.consumer.RecordingStream` 的环境，可采用连续事件流读取模式。

应支持：

- 事件注册。
- 事件过滤。
- 事件回调。
- 事件缓冲。
- 事件消费。
- 流关闭。
- 异常恢复。

流读取必须有背压和缓冲区上限。

### 8.4 事件流积压

当事件产生速度高于消费速度时：

- 记录队列积压。
- 记录丢弃事件数量（若可检测）。
- 限制内存使用。
- 触发背压。
- 根据策略降低采集量。
- 必要时停止 Recording。

不能在无限内存缓冲区中积累事件。

### 8.5 文件导出

在线 Recording 可按策略导出 JFR 文件。

建议支持：

- 定时导出。
- 手动导出。
- 录制结束导出。
- 资源预算触发导出。
- 异常退出前尽力保存。

导出必须记录文件完整性和录制时间范围。

---

## 9. 离线 JFR 文件处理

### 9.1 文件识别

支持 `.jfr` 文件。

文件导入后执行：

1. 文件存在性检查。
2. 文件大小检查。
3. 文件类型识别。
4. 文件完整性检查。
5. 元数据读取。
6. EventType 发现。
7. 时间范围识别。
8. JVM 环境识别。
9. 事件读取能力检查。

### 9.2 文件读取

V1.0 优先通过官方 JFR Consumer API 读取事件。

建议采用：

```text
RecordingFile
    ↓
Read Events
    ↓
Event Metadata
    ↓
Event Normalization
    ↓
Unified Event Store
```

### 9.3 大文件处理

大型 JFR 文件不得一次性加载到内存。

必须支持：

- 流式读取。
- 分批事件解析。
- 增量写入。
- 解析进度。
- 取消操作。
- 断点恢复或可重启任务。
- 临时文件清理。

### 9.4 Chunk 处理

JFR 文件内部由 Chunk 组成。

平台应理解 Chunk 的存在，以支持：

- 大文件处理。
- 时间范围读取。
- 元数据更新。
- 文件损坏定位。
- 分段解析。

但 V1.0 不要求自行实现全部 JFR 二进制编码和 Chunk 解码逻辑。

应优先使用官方 API，避免依赖不稳定的内部格式。

### 9.5 文件完整性

需要区分：

- 完整 Recording。
- 正常停止后导出的 Recording。
- JVM 异常退出留下的文件。
- 被截断的文件。
- 部分可解析文件。
- 不兼容版本文件。

部分可解析文件允许产生部分分析结果，但必须标记完整性状态。

---

## 10. 事件数据标准化

### 10.1 统一事件结构

所有 JFR 事件统一映射为：

```text
JfrEventRecord
├── EventIdentity
├── RecordingIdentity
├── JVMIdentity
├── EventType
├── EventTimestamp
├── EventDuration
├── EventFields
├── ThreadIdentity
├── StackTrace
├── SourceMetadata
├── DataQuality
└── RawReference
```

### 10.2 事件身份

Event Identity 应由：

- Recording ID。
- Event Sequence 或可用的事件位置标识。
- Event Type。
- Event Timestamp。
- 原始数据定位信息。

共同建立。

不得仅使用时间戳作为事件唯一标识。

### 10.3 时间与持续时间

JFR 事件可能是：

- Instant Event。
- Duration Event。
- Periodic Event。
- Sampled Event。

必须区分事件时间戳与事件持续时间。

Duration Event 的起止时间可以用于构建时间区间。

Instant Event 不应被虚构为具有持续时间。

### 10.4 原始字段保留

事件标准化不得丢弃：

- 原始字段名称。
- 原始字段类型。
- 原始字段值。
- 原始事件名称。
- 事件元数据版本。

字段转换应记录转换规则和版本。

---

## 11. Stack Trace 与方法身份

### 11.1 栈结构

JFR StackTrace 可能包含：

- Java Frame。
- Native Frame。
- JVM Internal Frame。
- Unknown Frame。

栈帧必须保留原始顺序。

### 11.2 Java Frame 身份

Java Frame 应关联：

- Class Name。
- ClassLoader。
- Method Name。
- Method Descriptor（若可获得）。
- Bytecode Index。
- Source Line。
- Module Information。
- Method Identity。

方法身份按照 JPA-02-007 定义。

不能只使用方法名称作为唯一标识。

### 11.3 栈帧完整性

可能存在：

- 栈截断。
- 符号缺失。
- JIT 内联。
- Native Frame 无法解析。
- JVM 内部帧不可见。
- 异步调用上下文断裂。

必须记录栈完整性和解析状态。

### 11.4 栈关联限制

JFR 中的栈帧不能自动等同于完整的业务方法调用链。

异步执行、虚拟线程切换、反射、动态代理和 JIT 内联均可能影响调用关系解释。

---

## 12. CPU Profile 与采样事件

### 12.1 JFR 执行采样

JFR 执行采样可用于分析 JVM 线程的执行热点。

需要记录：

- Sampling Event Type。
- Sampling Period。
- Sample Timestamp。
- Thread Identity。
- Stack Trace。
- Event Source。
- Sampling Configuration。

### 12.2 CPU 与 Wall-clock 区分

必须区分：

- CPU Sampling。
- Wall-clock Sampling。
- Thread CPU Time。
- Thread Wall-clock Time。
- Runnable Time。
- Blocked Time。
- Waiting Time。

不同 JFR 事件的具体采样语义应以事件定义为准。

不能将所有执行采样事件直接解释为 CPU 使用时间。

### 12.3 样本语义

JFR Sample 表示特定采样机制下的观测。

样本数量不能直接视为：

- 精确方法调用次数。
- 精确线程运行次数。
- 精确 CPU 时间。
- 精确方法执行时间。

若根据采样周期估算时间，必须记录估算方法、采样配置和误差限制。

### 12.4 与 CPU Profiler 的关系

JFR CPU 采样用于基础运行时热点分析。

当需要更丰富的 CPU/Wall-clock Profiling 能力时，应结合 JPA-03-006 CPU Profiler 集成规范。

---

## 13. 内存与对象分配事件

### 13.1 对象分配事件

JFR 可提供不同类型的对象分配观测。

需要区分：

- TLAB 内分配。
- TLAB 外分配。
- 分配样本。
- 线程分配统计。
- 老年代对象相关样本。

### 13.2 分配统计

每个分配事件应保留：

- Object Class。
- Thread Identity。
- Allocation Weight。
- Allocation Size（若提供）。
- Stack Trace。
- Sampling Type。
- Sampling Configuration。

### 13.3 采样估算

采样分配数据不得直接解释为完整对象分配清单。

估算必须考虑：

- 采样率。
- TLAB 机制。
- 事件权重。
- JDK 实现。
- 采集器配置。
- 事件丢失。

### 13.4 老对象样本

Old Object Sample 可用于分析特定对象存活情况，但不能替代 Heap Dump。

不能单独据此认定：

- 完整对象引用关系。
- 完整 GC Root 链。
- 对象保留大小。
- 内存泄漏根因。

---

## 14. GC 与 JVM 内部事件

### 14.1 GC 时间线

平台应根据 GC 事件构建：

- GC Cycle。
- GC Phase。
- GC Pause。
- Concurrent Phase。
- Heap Before/After。
- Collector Identity。

### 14.2 阶段关系

GC 阶段可能存在：

- 嵌套。
- 并行。
- 并发。
- 时间重叠。

不能将所有阶段持续时间直接求和作为 GC 总耗时。

### 14.3 Safepoint 分析

应独立记录：

- Safepoint 事件。
- Synchronization Duration。
- Safepoint Duration。
- VM Operation。
- 相关线程状态。

Safepoint 事件与 GC 事件需要通过时间和事件关系进行关联，但不能直接认定为同一事件。

### 14.4 JIT 事件

JIT 相关事件应标准化为：

- Compilation Task。
- Compilation Result。
- Compilation Failure。
- Deoptimization。
- Compiler Phase。
- Code Cache Observation。

更完整的编译分析由 JPA-04-010 负责。

---

## 15. 线程、锁与虚拟线程

### 15.1 线程关联

JFR 事件中的线程信息应映射到统一 Thread Identity。

关联信息可能包括：

- Java Thread ID。
- OS Thread ID。
- Thread Name。
- Thread Group。
- Thread Type。
- Thread Lifecycle。

具体字段是否可用依赖 JDK 和事件类型。

### 15.2 虚拟线程

Java 21 及后续版本可能提供虚拟线程相关 JFR 事件。

平台应区分：

- Virtual Thread。
- Platform Thread。
- Carrier Thread。
- Mount。
- Unmount。
- Pinning。

不得把 Carrier Thread 的 CPU 时间直接分配给某个虚拟线程。

### 15.3 锁事件

锁事件应映射为：

- Monitor Enter。
- Monitor Wait。
- Park。
- Lock Contention。
- Lock Hold。
- 其他同步事件。

应保留锁对象身份信息的可用性状态。

锁对象身份可能受到对象标识和事件字段限制，不能假设始终可以跨事件稳定关联。

---

## 16. 时间语义与跨源关联

### 16.1 JFR 时间信息

每个事件应保留：

- Event Timestamp。
- Event Duration。
- Start Time（可推导时）。
- End Time（可推导时）。
- Recording Start Time。
- Recording End Time。
- Clock Metadata。
- Timestamp Precision。

### 16.2 时间精度

JFR 事件时间戳通常具有较高精度，但不同事件、JDK 实现及采集方式的时间语义仍需确认。

不得将高精度时间戳等同于高准确度的跨机器时钟同步。

### 16.3 跨源关联

JFR 可以与以下数据关联：

- JMX Metric。
- CPU Profile。
- GC Log。
- Thread Dump。
- Trace / Span。
- Application Log。
- JVM Lifecycle。

关联时必须保留：

- 时间窗口。
- 时钟来源。
- 时间精度。
- 线程身份。
- JVM 身份。
- 来源类型。
- 关联算法。
- 关联置信度。

时间重叠不等于因果关系。

### 16.4 Trace 关联

若应用使用 OpenTelemetry 或其他上下文传播机制，可以通过自定义 JFR Event 或业务事件字段传递 Trace Context。

但必须区分：

- JFR Event。
- Trace。
- Span。
- Span Event。

JFR 事件并不天然具有 Trace ID 和 Span ID。

没有明确上下文传播证据时，不得仅凭时间重叠建立确定的 Trace 归属。

---

## 17. 数据质量与丢失检测

### 17.1 质量维度

- Recording Completeness。
- Event Loss。
- Event Parsing Completeness。
- Stack Trace Completeness。
- Metadata Completeness。
- Timestamp Quality。
- Field Availability。
- Sampling Quality。

### 17.2 事件丢失

JFR 事件丢失可能与：

- 缓冲区容量。
- 事件产生速率。
- 消费速度。
- 录制配置。
- JVM 资源压力。
- 文件截断。

有关。

应尽可能利用 JFR 提供的丢失事件统计或元数据识别丢失情况。

如果某类丢失无法准确检测，应标记为 UNKNOWN，而不是报告零丢失。

### 17.3 部分解析

文件解析失败时允许保留已成功解析的事件。

必须记录：

- 已解析事件数量。
- 未解析区间。
- 失败位置。
- 失败原因。
- 文件完整性。
- 解析器版本。

### 17.4 质量等级

建议：

| 等级 | 说明 |
|---|---|
| Q0 | 完整、可验证 |
| Q1 | 存在轻微字段缺失 |
| Q2 | 部分事件或栈信息缺失 |
| Q3 | 事件丢失或时间质量异常 |
| Q4 | 文件严重损坏或解析结果不可用于可靠分析 |

质量等级不能替代具体质量问题记录。

---

## 18. 安全与资源控制

### 18.1 权限控制

JFR 操作需要明确授权：

- 查询 Recording。
- 创建 Recording。
- 修改 Recording。
- 启动 Recording。
- 停止 Recording。
- 导出文件。
- 读取 JFR 文件。
- 删除录制文件。

### 18.2 生产环境保护

生产环境默认采用低开销配置。

高开销采集必须：

1. 说明采集目的。
2. 评估潜在开销。
3. 配置最大持续时间。
4. 配置文件大小上限。
5. 配置 CPU 和内存预算。
6. 获得用户授权。
7. 保留审计记录。

### 18.3 文件保护

JFR 文件可能包含：

- 方法调用栈。
- 类名和方法名。
- 线程名称。
- 应用内部路径。
- Socket 信息。
- 文件访问信息。
- 系统属性。
- 自定义事件数据。

必须按照敏感运行时数据管理。

### 18.4 数据保留

支持：

- 原始 JFR 文件保留。
- 标准化事件保留。
- 事件索引保留。
- 解析临时文件清理。
- 文件压缩与归档。
- 用户主动删除。

删除原始文件时，应明确标准化事件是否仍可用于分析。

---

## 19. Rust 与 Java Bridge 技术架构

### 19.1 总体架构

```mermaid
flowchart TB
    A[Desktop / CLI / Agent Skill]
    B[Rust Core]
    C[JFR Collector]
    D[Java JFR Bridge]
    E[JFR API]
    F[Target JVM]
    G[Raw JFR File]
    H[Event Normalizer]
    I[Event Store]
    J[Analysis Engine]

    A --> B
    B --> C
    C --> D
    D --> E
    E --> F
    F --> E
    E --> D
    D --> G
    G --> H
    H --> I
    I --> J
```

### 19.2 Java Bridge

Java Bridge 负责：

- JFR API 适配。
- Recording 生命周期管理。
- Recording 配置。
- 在线事件流。
- 文件导出。
- 文件读取。
- EventType 元数据发现。
- 原始事件序列化。

### 19.3 Rust Core

Rust 负责：

- 采集任务编排。
- Recording 任务状态。
- Bridge 进程管理。
- 文件管理。
- 数据标准化。
- 事件索引。
- 数据持久化。
- 质量管理。
- 跨源关联。
- 分析引擎调用。

### 19.4 Bridge 协议

建议采用版本化 IPC。

第一阶段使用 JSON Lines，后续可按性能需求升级为 Protobuf。

请求示例：

```json
{
  "protocol_version": "1.0",
  "request_id": "jfr-req-001",
  "operation": "start_recording",
  "payload": {
    "recording_name": "production-diagnostic",
    "configuration": "low-overhead",
    "duration_seconds": 120,
    "max_size_bytes": 268435456
  }
}
```

响应示例：

```json
{
  "protocol_version": "1.0",
  "request_id": "jfr-req-001",
  "success": true,
  "result": {
    "recording_id": "recording-001",
    "state": "RUNNING"
  }
}
```

### 19.5 Java 版本策略

Java Bridge 应提供明确的最低 JDK 兼容策略。

需要注意：

- JFR 在不同 JDK 版本中的 API 可用性不同。
- JDK 8 的 JFR 能力和后续 JDK 版本并不完全相同。
- 不同 JDK 发行版可能存在授权和功能差异。
- 不能仅凭 Java 版本判断 JFR 所有功能均可用。

Bridge 必须执行运行时能力检测。

如果目标 JVM 不支持所需 JFR 能力，应返回明确的 Unsupported 状态。

### 19.6 JFR 文件解析策略

V1.0 采用官方 JFR Consumer API 作为主要解析路径。

Rust 可在后续阶段发展独立解析能力，但需要满足：

- 公开格式兼容性研究。
- 多 JDK 文件测试。
- Chunk 兼容性测试。
- 元数据变化测试。
- 文件损坏恢复测试。
- 与官方 API 的结果一致性验证。

在独立解析能力成熟前，不得将内部格式解析器作为唯一生产路径。

---

## 20. 存储模型

### 20.1 主要实体

```text
JfrRecording
JfrRecordingConfiguration
JfrRecordingState
JfrFile
JfrChunk
JfrEventType
JfrEventMetadata
JfrEventRecord
JfrEventField
JfrStackTrace
JfrStackFrame
JfrCollectionTask
JfrDataQuality
JfrSourceReference
```

### 20.2 SQLite 表建议

| 表名 | 用途 |
|---|---|
| jfr_recordings | Recording 信息 |
| jfr_recording_configs | Recording 配置 |
| jfr_recording_states | 状态变更历史 |
| jfr_files | JFR 文件索引 |
| jfr_chunks | Chunk 元数据 |
| jfr_event_types | EventType 元数据 |
| jfr_event_metadata | 事件字段元数据 |
| jfr_event_index | 事件索引 |
| jfr_stack_traces | 调用栈 |
| jfr_stack_frames | 栈帧 |
| jfr_quality_records | 数据质量 |
| jfr_collection_tasks | 采集任务 |

### 20.3 大规模事件存储

JFR 可能包含大量事件。

不建议将所有高频原始事件都直接以单条 SQLite 记录长期保存。

建议：

- SQLite 保存 Recording、元数据和索引。
- 原始 JFR 文件采用文件存储。
- 大规模标准化事件可采用分批文件存储。
- 后续可使用 Arrow / Parquet 作为分析数据格式。
- 常用查询字段建立索引。
- 大文件解析采用增量批次。

### 20.4 原始数据保留

必须支持原始 JFR 文件与标准化事件之间的引用关系。

每条标准化事件应能定位到：

- 原始文件。
- Recording。
- Chunk 或可用文件位置。
- EventType。
- 原始字段。

---

## 21. 采集任务与故障处理

### 21.1 任务状态

统一采集任务状态：

```text
CREATED
PENDING_AUTHORIZATION
QUEUED
RUNNING
PARTIAL
COMPLETED
FAILED
CANCELLED
TIMEOUT
```

### 21.2 故障处理

| 故障 | 处理 |
|---|---|
| JVM 不支持 JFR | 标记 Unsupported |
| Recording 创建失败 | 保存错误并结束任务 |
| Recording 启动失败 | 记录配置和环境信息 |
| 事件流积压 | 背压或降低采集量 |
| 文件导出失败 | 保留 Recording 状态并允许受控重试 |
| 文件损坏 | 尝试部分解析 |
| Bridge 崩溃 | 清理资源并恢复可恢复任务 |
| JVM 退出 | 尽力保存已有数据 |
| 磁盘空间不足 | 停止高开销采集并告警 |
| 文件超限 | 根据策略停止或轮转 |

### 21.3 可恢复性

需要区分：

- 可恢复 Recording。
- 可恢复文件导出。
- 可恢复文件解析。
- 不可恢复在线事件流。

不能承诺任意异常情况下都能无损恢复 Recording。

---

## 22. 测试与验收

### 22.1 功能测试

- Recording 创建与配置。
- Recording 启停。
- Recording 文件导出。
- Recording 状态管理。
- EventType 发现。
- EventField 元数据读取。
- 在线事件流。
- 离线文件读取。
- Stack Trace 解析。
- Chunk 处理。
- 未知事件处理。

### 22.2 事件语义测试

- CPU Sample。
- Object Allocation。
- GC Pause。
- GC Phase。
- Monitor Enter。
- Thread Park。
- Class Load。
- Class Unload。
- JIT Compilation。
- Deoptimization。
- Safepoint。
- I/O Event。

### 22.3 兼容性测试

覆盖：

- Java 8（根据具体发行版和 JFR 能力声明）。
- Java 11。
- Java 17。
- Java 21。
- Java 25。
- 不同 HotSpot 发行版。
- 支持 JFR 的其他 JVM 实现。

### 22.4 数据质量测试

- 文件截断。
- Chunk 损坏。
- 未知事件。
- 字段缺失。
- 栈截断。
- 事件丢失。
- 时间戳异常。
- Recording 重叠。
- 不同版本元数据差异。

### 22.5 性能测试

- 低开销配置。
- 常规事件配置。
- 高事件量配置。
- 长时间 Recording。
- 大文件解析。
- 事件流积压。
- 磁盘空间限制。
- Bridge 内存占用。

### 22.6 验收标准

1. 支持 JFR 能力检测。
2. 支持 Recording 生命周期管理。
3. 支持在线与离线采集。
4. 支持 EventType 和 EventField 元数据发现。
5. 支持标准 JFR API 文件读取。
6. 支持事件结构标准化。
7. 支持调用栈和线程信息解析。
8. 支持 GC、CPU、内存、线程、锁、JIT 等核心事件分类。
9. 支持未知事件和未知字段保留。
10. 支持 Recording 资源预算。
11. 支持事件质量和丢失状态管理。
12. 支持原始文件与标准化事件关联。
13. 支持 Java Bridge 与 Rust Core 版本化通信。
14. 不将采样事件解释为精确调用次数。
15. 不将时间相关性直接解释为因果关系。

---

## 23. 与其他规范的关系

| 规范 | 关系 |
|---|---|
| JPA-02-006 | 线程和锁本体 |
| JPA-02-007 | 类、方法和栈帧身份 |
| JPA-02-009 | JVM 事件本体 |
| JPA-02-011 | 时间语义和跨源关联 |
| JPA-02-012 | 统一性能数据模型 |
| JPA-03-001 | 统一采集架构 |
| JPA-03-002 | JMX 管理指标采集 |
| JPA-03-004 | Attach 与动态诊断 |
| JPA-03-005 | JVMTI Agent |
| JPA-03-006 | CPU Profiler |
| JPA-03-008 | GC Log |
| JPA-03-009 | OpenTelemetry |
| JPA-04-001 | 统一事件处理 |
| JPA-04-002 | CPU Profile 分析 |
| JPA-04-006 | GC 分析引擎 |
| JPA-04-007 | 线程与锁分析 |
| JPA-04-010 | JVM 内部机制分析 |
| JPA-04-012 | 根因分析引擎 |

---

## 24. 版本演进

### V1.0

- JFR 能力检测。
- Recording 生命周期管理。
- 标准事件读取。
- 在线与离线采集。
- 基础事件标准化。
- Stack Trace 解析。
- Java Bridge。
- 原始文件管理。
- SQLite 元数据与索引。

### V1.1

- 更完善的事件配置模板。
- 虚拟线程事件增强。
- 事件流实时处理优化。
- Chunk 级别索引。
- 大文件解析优化。

### V1.2

- JFR 与 CPU Profile 深度关联。
- JFR 与 GC Log 交叉验证。
- JFR 与 Trace / Span 关联。
- 智能事件配置推荐。
- 自适应采集开销控制。

### V2.0

- 高性能独立事件解析能力。
- 大规模事件流处理。
- 历史 Recording 智能对比。
- 自动性能异常检测。
- 多 JVM 实例联合分析。

---

## 25. 规范总结

JFR 是平台进行 JVM 运行时深度观测的核心数据来源。

本规范确定以下技术决策：

1. 优先使用官方 JFR API。
2. 采用 Rust Core + Java JFR Bridge。
3. 统一管理 Recording 生命周期。
4. 支持在线录制和离线文件分析。
5. 使用运行时 EventType 元数据检测兼容性。
6. 保留原始事件、字段、栈帧和时间语义。
7. 将 JFR 事件映射到统一性能数据模型。
8. 高开销事件必须受到资源预算和授权约束。
9. 不把采样事件当作精确调用记录。
10. 不将 JFR 时间重叠直接解释为因果关系。
11. 原始 JFR 文件必须能够追溯到标准化事件。
12. JFR 与 JMX、CPU Profiler、GC Log、Trace 等数据源共同构成完整 JVM 观测体系。

**JFR 采集规范为后续 CPU、内存、GC、线程、锁、JIT 和 JVM 内部分析引擎提供核心事件数据基础。**