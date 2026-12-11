# JPA-03-002 JMX 采集规范

- **规范编号**：JPA-03-002
- **规范名称**：JMX 采集规范
- **英文名称**：JMX Data Collection Specification
- **版本**：V1.0
- **状态**：初稿
- **所属系列**：JPA-03 采集与集成架构
- **适用产品**：Java Performance Intelligence Platform
- **技术基线**：Rust + Java JMX Bridge
- **关联规范**：
  - JPA-02-001《JVM 性能分析领域本体规范》
  - JPA-02-002《JVM 实例与运行环境本体规范》
  - JPA-02-011《时间与关联语义规范》
  - JPA-02-012《统一性能数据模型规范》
  - JPA-03-001《JVM 数据采集总体规范》
  - JPA-03-003《JFR 采集规范》
  - JPA-03-004《Attach 与动态诊断规范》
  - JPA-07-001《Rust 总体技术架构规范》

---

## 1. 概述

### 1.1 建设目的

建立统一、可靠、安全、可扩展的 JMX 采集能力，为 JVM 性能分析平台提供运行时管理指标和 JVM 状态数据。

JMX 是 Java 平台标准管理机制，能够通过 MBean 暴露 JVM、操作系统及应用运行状态。

本平台将 JMX 作为基础运行时观测数据源，重点采集：

1. JVM 运行状态。
2. Heap 与 Non-Heap 内存状态。
3. Memory Pool 状态。
4. GC 次数与累计耗时。
5. JVM 线程数量与线程状态。
6. 类加载与卸载统计。
7. JVM CPU 和进程 CPU 指标。
8. Direct Buffer 与相关内存池状态。
9. JVM 运行时间及运行参数。
10. HotSpot 扩展管理信息。

### 1.2 核心设计原则

| 原则 | 说明 |
|---|---|
| 标准优先 | 优先使用 Java 平台标准 MBean |
| 能力检测 | 不假设所有 JVM、JDK 版本均支持相同属性 |
| 只读优先 | 默认只执行属性读取和元数据查询 |
| 语义明确 | 区分 Counter、Gauge、Info |
| 来源可追溯 | 每条观测数据保留 MBean、属性和采集器信息 |
| 低开销 | 控制采样频率、请求数量和响应数据规模 |
| 安全优先 | 远程 JMX 必须具备认证、授权和安全传输机制 |
| 统一模型 | 将 JMX 原始数据映射为平台统一性能数据模型 |

### 1.3 适用范围

包括：

- 本地 JVM MBeanServer 连接。
- 远程 JMX 连接。
- 标准 MBean 和 MXBean 读取。
- HotSpot 扩展 MBean 读取。
- MBean 元数据发现。
- 属性采样与指标标准化。
- CompositeData 和 TabularData 解析。
- JMX Notification 订阅。
- JMX 采集异常处理。
- JMX 采集数据质量管理。

### 1.4 非目标

JMX 采集器不负责：

- CPU 采样 Profiling。
- 方法级调用次数精确统计。
- 完整方法调用栈采集。
- Heap Dump 生成与解析。
- 对象分配调用点分析。
- GC 原始事件完整记录。
- 字节码增强。
- 任意 MBean 操作执行。
- JVM 参数修改。
- JVM 生命周期管理。

上述能力由其他采集器或诊断模块负责。

---

## 2. JMX 技术模型

### 2.1 JMX 架构

JMX 由管理端、连接器、MBeanServer 和 MBean 构成。

```mermaid
flowchart TB
    A[JMX Client] --> B[JMX Connector]
    B --> C[MBeanServerConnection]
    C --> D[MBeanServer]
    D --> E[Platform MBeans]
    D --> F[Application MBeans]
    D --> G[Vendor MBeans]
    E --> H[JVM Runtime]
    E --> I[Memory]
    E --> J[Garbage Collector]
    E --> K[Threading]
```

### 2.2 核心概念

| 概念 | 说明 |
|---|---|
| MBeanServer | MBean 管理容器 |
| MBean | 管理对象 |
| ObjectName | MBean 唯一名称 |
| MBeanInfo | MBean 元数据 |
| MBeanAttributeInfo | 属性定义 |
| MBeanOperationInfo | 操作定义 |
| MBeanNotificationInfo | 通知定义 |
| MBeanServerConnection | MBeanServer 访问接口 |
| JMXConnector | JMX 连接器 |
| JMXServiceURL | JMX 服务地址 |
| MXBean | 支持标准类型映射的 MBean |

### 2.3 ObjectName

ObjectName 用于唯一标识 MBean。

典型格式：

```text
domain:key=value,key2=value2
```

标准 JVM MBean 示例：

```text
java.lang:type=Memory
java.lang:type=Threading
java.lang:type=Runtime
java.lang:type=OperatingSystem
java.lang:type=ClassLoading
```

采集器必须完整保存：

- ObjectName。
- Domain。
- Key Properties。
- MBean 类型。
- MBean 元数据。
- 首次发现时间。
- 最近发现时间。
- 注册状态。

不得仅使用 ObjectName 字符串作为跨 JVM 的全局身份。

### 2.4 MBean 动态生命周期

MBean 可以动态注册或注销。

采集器应支持：

- MBean 注册发现。
- MBean 注销识别。
- 元数据更新。
- 属性集合变化。
- MBean 暂时不可访问。
- MBean 实例重新注册。

MBean 消失不应被解释为 JVM 实例退出。

---

## 3. MBean 采集范围

### 3.1 标准 Platform MBeans

优先采集以下标准管理接口：

| MBean | ObjectName | 主要能力 |
|---|---|---|
| RuntimeMXBean | java.lang:type=Runtime | JVM 运行信息 |
| OperatingSystemMXBean | java.lang:type=OperatingSystem | 操作系统与进程指标 |
| MemoryMXBean | java.lang:type=Memory | Heap/Non-Heap |
| MemoryPoolMXBean | java.lang:type=MemoryPool,name=* | 内存池状态 |
| GarbageCollectorMXBean | java.lang:type=GarbageCollector,name=* | GC 统计 |
| ThreadMXBean | java.lang:type=Threading | 线程状态 |
| ClassLoadingMXBean | java.lang:type=ClassLoading | 类加载统计 |
| CompilationMXBean | java.lang:type=Compilation | 编译统计 |
| BufferPoolMXBean | java.nio:type=BufferPool,name=* | Buffer Pool |

不同 JDK 版本的属性和扩展接口可能存在差异。

采集器必须在运行时检查属性是否存在，不得将某个 JDK 版本的完整属性集合硬编码为所有 JVM 的必备能力。

### 3.2 RuntimeMXBean

重点属性：

| 属性 | 类型 | 语义 |
|---|---|---|
| Name | String | JVM 运行时名称 |
| VmName | String | JVM 名称 |
| VmVendor | String | JVM 厂商 |
| VmVersion | String | JVM 版本 |
| SpecName | String | JVM 规范名称 |
| SpecVersion | String | JVM 规范版本 |
| StartTime | Long | JVM 启动时间 |
| Uptime | Long | JVM 运行时长 |
| InputArguments | List | JVM 启动参数 |
| SystemProperties | Map | 系统属性 |

安全要求：

- InputArguments 可能包含密码、Token 和敏感连接信息。
- SystemProperties 可能包含敏感配置。
- 默认不采集完整 SystemProperties。
- InputArguments 必须经过敏感信息过滤。
- 需要提供脱敏规则和审计记录。

### 3.3 OperatingSystemMXBean

主要指标：

- AvailableProcessors。
- SystemLoadAverage。
- ProcessCpuLoad。
- SystemCpuLoad。
- ProcessCpuTime。
- TotalPhysicalMemorySize。
- FreePhysicalMemorySize。
- TotalSwapSpaceSize。
- FreeSwapSpaceSize。

部分指标属于 JDK 或厂商扩展，并非所有版本都具备。

应将指标分为：

1. 标准接口指标。
2. 扩展接口指标。
3. 厂商专有指标。
4. 不可用指标。

### 3.4 MemoryMXBean

主要属性：

- HeapMemoryUsage。
- NonHeapMemoryUsage。
- ObjectPendingFinalizationCount。

MemoryUsage 包含：

| 属性 | 说明 |
|---|---|
| Init | 初始内存值 |
| Used | 当前已使用内存 |
| Committed | JVM 已提交内存 |
| Max | 最大可用内存 |

必须保留原始值。

特别注意：

- Max 可能为 -1，表示未定义。
- Init 可能为 -1，表示未定义。
- Used 不应直接等同于实际物理内存占用。
- Committed 不等同于操作系统实际驻留内存。
- Heap 与 Non-Heap 不得混为一个内存池。

### 3.5 MemoryPoolMXBean

每个 MemoryPool 应独立采集。

主要属性：

- Name。
- Type。
- Usage。
- PeakUsage。
- CollectionUsage。
- UsageThreshold。
- UsageThresholdExceeded。
- CollectionUsageThreshold。
- CollectionUsageThresholdExceeded。

其中：

- Usage 表示当前内存池使用状态。
- PeakUsage 表示历史峰值状态。
- CollectionUsage 表示最近一次 GC 后可用的相关使用状态，具体语义依赖内存池实现。
- Threshold 相关属性可能不支持。

MemoryPool 名称可能因 JDK 版本、GC 算法和厂商而变化。

不得根据固定名称直接推断唯一 GC 算法或内存区域语义。

应采用：

```text
MemoryPool Name
+ Pool Type
+ JVM Vendor
+ JDK Version
+ GC Configuration
```

联合识别内存池。

### 3.6 GarbageCollectorMXBean

主要属性：

| 属性 | 类型 | 语义 |
|---|---|---|
| Name | String | Collector 名称 |
| CollectionCount | Long | 累计 GC 次数 |
| CollectionTime | Long | 累计 GC 时间 |
| MemoryPoolNames | String[] | 关联内存池 |

CollectionCount 和 CollectionTime 属于累计指标。

采集器应保存原始值，并通过相邻有效采样计算增量：

```text
GC Count Delta = Current Count - Previous Count

GC Time Delta = Current Time - Previous Time
```

必须处理：

- JVM 重启。
- Collector 变化。
- Counter 重置。
- Collector 暂时不可用。
- 负增量。
- 采样间隔不一致。

GC Time 是管理接口提供的累计时间统计，不应直接视为应用实际 Stop-The-World 停顿总时间。

并发 GC、并行 GC 和不同 Collector 的统计语义可能不同。

需要准确的 GC 事件时间线和暂停事件，应使用 JFR 或 GC Log。

### 3.7 ThreadMXBean

主要属性：

- ThreadCount。
- PeakThreadCount。
- DaemonThreadCount。
- TotalStartedThreadCount。
- CurrentThreadCpuTime。
- CurrentThreadUserTime。
- ThreadCpuTimeSupported。
- ThreadCpuTimeEnabled。
- ObjectMonitorUsageSupported。
- SynchronizerUsageSupported。

可通过接口读取：

- getAllThreadIds。
- getThreadInfo。
- getThreadCpuTime。
- getThreadUserTime。

线程采集必须限制：

- 最大线程数。
- 每次请求返回数量。
- 栈深度。
- 请求频率。
- 单次采集超时。

线程 CPU Time 需要检查支持状态和启用状态。

启用线程 CPU 时间测量可能带来额外开销，不能在没有授权和资源评估的情况下自动开启。

#### 3.7.1 虚拟线程限制

JMX ThreadMXBean 的传统线程管理模型主要围绕平台线程设计。

Java 21 引入虚拟线程后，不能假设：

- 所有虚拟线程都能通过传统 ThreadMXBean 完整枚举。
- 虚拟线程与 Carrier Thread 可以一一对应。
- Carrier Thread CPU 时间可以直接归属于某个虚拟线程。
- 传统线程数量可以代表 JVM 内全部逻辑并发任务数量。

虚拟线程诊断应结合 JFR、专门的线程诊断能力和其他运行时观测机制。

JMX 采集结果必须标注线程模型及可观测性限制。

### 3.8 ClassLoadingMXBean

主要属性：

- LoadedClassCount。
- TotalLoadedClassCount。
- UnloadedClassCount。
- Verbose。

其中：

- LoadedClassCount 是当前已加载类数量。
- TotalLoadedClassCount 是 JVM 启动以来累计加载类数量。
- UnloadedClassCount 是 JVM 启动以来累计卸载类数量。

类数量持续增长不能单独证明 ClassLoader 泄漏。

应结合 ClassLoader、类卸载事件、Heap Dump 和相关运行时证据进行分析。

### 3.9 CompilationMXBean

主要属性：

- Name。
- TotalCompilationTime。
- CompilationTimeMonitoringSupported。

TotalCompilationTime 通常表示累计编译耗时。

它不等于应用线程 CPU 时间，也不等于整个 JVM 的 JIT 编译资源消耗。

更深入的 JIT 编译、反优化和内联事件应使用 JFR 或 JVM 专用事件源。

### 3.10 BufferPoolMXBean

主要属性：

- Name。
- Count。
- MemoryUsed。
- TotalCapacity。

应关注：

- Direct Buffer Pool。
- Mapped Buffer Pool。
- 其他 JVM 暴露的 Buffer Pool。

MemoryUsed、TotalCapacity 和 Count 必须作为独立指标保存。

Buffer Pool 指标不能直接代表 JVM 全部 Native Memory。

---

## 4. HotSpot 扩展 MBean

### 4.1 扩展范围

HotSpot JVM 可能暴露以下扩展管理接口：

- HotSpotDiagnosticMXBean。
- DiagnosticCommand。
- HotSpotRuntime 相关管理接口。
- 其他 HotSpot 内部管理 MBean。

这些接口不能被视为所有 JVM 实现的通用标准。

### 4.2 HotSpotDiagnosticMXBean

可能支持：

- VM Option 查询。
- VM Option 设置。
- Heap Dump 操作。
- 诊断相关功能。

本平台默认仅允许读取经过批准的诊断信息。

以下操作属于高风险操作：

- 修改 VM Option。
- 生成 Heap Dump。
- 其他可能影响 JVM 运行状态的操作。

必须进入 JPA-05 诊断操作授权体系。

### 4.3 DiagnosticCommand

DiagnosticCommand 可能暴露 JVM 诊断命令。

例如：

- VM.version。
- VM.flags。
- VM.command_line。
- GC.heap_info。
- Thread.print。

具体命令及参数因 JDK 版本而异。

不得默认允许任意 DiagnosticCommand 执行。

命令必须进入白名单，并明确：

- 权限。
- 资源开销。
- 执行超时。
- 输出数据量。
- 数据脱敏。
- 审计信息。

### 4.4 厂商扩展

其他 JVM 可能提供自身管理接口。

采集器通过能力声明机制识别扩展：

```text
JmxCapability
├── StandardPlatformMBean
├── HotSpotExtension
├── VendorExtension
└── ApplicationMBean
```

未知 MBean 不得自动执行操作。

---

## 5. MBean 发现与元数据管理

### 5.1 发现流程

```mermaid
flowchart TD
    A[Connect JMX] --> B[Get MBean Domains]
    B --> C[Query MBean Names]
    C --> D[Read MBeanInfo]
    D --> E[Parse Attributes]
    E --> F[Build Capability Registry]
    F --> G[Schedule Collection]
```

### 5.2 发现策略

支持：

- 初始全量发现。
- 指定 Domain 查询。
- 指定 ObjectName 查询。
- 周期性增量检查。
- 动态注册变化检测。

默认不应每个采样周期都执行全量 MBean 枚举。

### 5.3 元数据缓存

缓存内容：

- ObjectName。
- MBeanInfo。
- AttributeInfo。
- OpenType 信息。
- 属性可读性。
- 属性类型。
- 发现时间。
- 最近验证时间。

缓存失效条件：

- JVM 重启。
- MBean 注销。
- MBean 元数据变化。
- 连接重建后发现环境变化。
- 用户主动刷新。

### 5.4 动态 MBean

对于动态注册的 MBean：

1. 定期检查目标 ObjectName。
2. 检测新增对象。
3. 检测已删除对象。
4. 更新属性元数据。
5. 更新采集任务。
6. 保留历史指标来源标识。

应用 MBean 可能包含不稳定或敏感属性，不应默认采集所有应用 MBean。

---

## 6. 属性读取与数据解析

### 6.1 基础属性类型

支持：

- Boolean。
- Integer。
- Long。
- Float。
- Double。
- String。
- 数组。
- CompositeData。
- TabularData。
- OpenType。
- 受支持的标准复合对象。

对于不支持的类型，应记录 Unsupported，而不是直接转换为字符串后丢失结构信息。

### 6.2 CompositeData

MemoryUsage 等对象通常以 CompositeData 形式返回。

必须支持：

- Key 发现。
- 类型识别。
- 数值提取。
- 空值处理。
- 类型验证。
- 结构化序列化。

示例：

```json
{
  "type": "CompositeData",
  "fields": {
    "init": 268435456,
    "used": 536870912,
    "committed": 1073741824,
    "max": 2147483648
  }
}
```

以上数据仅为结构示例，不代表实际 JVM 指标。

### 6.3 TabularData

支持按表格结构解析：

- Index Names。
- Row Type。
- Column Type。
- Row Values。

必须限制：

- 最大行数。
- 最大字段数量。
- 最大递归深度。
- 最大序列化字节数。

### 6.4 递归保护

解析器必须防止：

- 超深嵌套。
- 超大数组。
- 超大表格。
- 非法 OpenType。
- 不支持的对象类型。
- 序列化资源耗尽。

达到限制时，产生部分解析结果和明确的数据质量标记。

---

## 7. 指标语义与映射

### 7.1 指标分类

| 类型 | 说明 | 示例 |
|---|---|---|
| Gauge | 瞬时值 | Heap Used |
| Counter | 累计值 | GC Count |
| Info | 描述性信息 | JVM Version |
| State | 状态值 | Threading Supported |

必须为每项指标定义：

- Metric Name。
- Metric Type。
- Unit。
- Description。
- Source MBean。
- Source Attribute。
- Sampling Policy。
- Aggregation Policy。
- Reset Semantics。

### 7.2 CPU 指标

CPU 指标必须区分：

| 指标 | 语义 |
|---|---|
| ProcessCpuTime | 进程累计 CPU 时间 |
| ProcessCpuLoad | 进程 CPU 使用率估计 |
| SystemCpuLoad | 系统 CPU 使用率估计 |
| AvailableProcessors | JVM 可见逻辑处理器数量 |
| SystemLoadAverage | 系统负载平均值 |

注意：

1. ProcessCpuTime 是累计时间。
2. ProcessCpuLoad 是采样窗口上的估计值。
3. SystemCpuLoad 是系统维度估计值。
4. SystemLoadAverage 不是 CPU 使用率。
5. AvailableProcessors 不一定等于物理 CPU 核数。
6. 容器 CPU 配额和 JVM 可见处理器数可能存在差异。

进程 CPU 利用率也可以通过 CPU Time 差分估算：

```text
CPU Utilization =
    Delta ProcessCpuTime
    / (ElapsedTime × EffectiveProcessorCapacity)
```

其中 EffectiveProcessorCapacity 必须有明确的处理器容量语义。

若使用宿主机逻辑处理器数作为分母，得到的指标与使用容器 CPU 配额作为分母的指标含义不同，不能混合比较。

JMX 原生 ProcessCpuLoad 的计算语义应保留为原始来源指标，不应与自定义差分估算指标混为一谈。

### 7.3 内存指标

标准化映射：

| 原始指标 | 统一指标建议 |
|---|---|
| HeapMemoryUsage.used | jvm.memory.heap.used |
| HeapMemoryUsage.committed | jvm.memory.heap.committed |
| HeapMemoryUsage.max | jvm.memory.heap.max |
| NonHeapMemoryUsage.used | jvm.memory.nonheap.used |
| MemoryPool.Usage.used | jvm.memory.pool.used |
| MemoryPool.PeakUsage.used | jvm.memory.pool.peak_used |
| BufferPool.MemoryUsed | jvm.buffer.memory.used |
| BufferPool.TotalCapacity | jvm.buffer.capacity |

统一单位采用 Byte。

原始单位和转换过程必须保留。

### 7.4 GC 指标

统一指标建议：

- jvm.gc.collection.count。
- jvm.gc.collection.time。
- jvm.gc.collection.count.delta。
- jvm.gc.collection.time.delta。

Counter 差分必须关联：

- JVMInstance。
- Collector Identity。
- 采样时间。
- 前一有效值。
- 当前有效值。
- 计数器重置状态。

### 7.5 线程指标

统一指标建议：

- jvm.threads.live。
- jvm.threads.peak。
- jvm.threads.daemon。
- jvm.threads.started.total。
- jvm.threads.cpu.time。
- jvm.threads.user.time。

线程数量是瞬时状态或累计计数，必须区分。

线程 CPU Time 不能与线程 Wall-clock Time 混淆。

### 7.6 类加载指标

统一指标建议：

- jvm.classes.loaded。
- jvm.classes.loaded.total。
- jvm.classes.unloaded.total。

Total 指标必须标记为 Counter。

---

## 8. 采样调度

### 8.1 采样分组

不同类型指标采用不同采样频率。

建议初始配置：

| 采集组 | 默认间隔 | 说明 |
|---|---:|---|
| JVM 基础状态 | 10 秒 | Uptime、版本等 |
| CPU 指标 | 5 秒 | 进程与系统 CPU |
| Heap/Non-Heap | 5 秒 | 内存使用情况 |
| Memory Pool | 10 秒 | 内存池状态 |
| GC 指标 | 5 秒 | 累计值差分 |
| 线程数量 | 5 秒 | 线程统计 |
| 线程详细信息 | 按需 | 不作为默认高频任务 |
| 类加载 | 10 秒 | 类加载统计 |
| Buffer Pool | 10 秒 | Buffer 状态 |
| 扩展 MBean | 按需 | 需要能力检测 |

上述频率属于默认建议，不是固定协议要求。

### 8.2 调度要求

必须支持：

- 独立采样组。
- 动态调整频率。
- 用户自定义间隔。
- 单任务超时。
- 并发请求限制。
- 失败退避。
- 背压。
- 任务取消。

### 8.3 采集请求合并

对于同一个 JVM：

- 相同采样周期内尽可能合并请求。
- 避免重复读取相同 MBean 属性。
- 避免多任务同时执行全量 MBean 查询。
- 限制并行属性读取数量。

不能为减少请求而无限制扩大单次读取范围。

### 8.4 超时与背压

每个请求需要：

- Connect Timeout。
- Read Timeout。
- Operation Timeout。
- Maximum Response Size。

出现超时后：

1. 标记采集失败。
2. 保留失败原因。
3. 不将旧数据冒充新数据。
4. 触发退避策略。
5. 根据策略决定是否重连。

---

## 9. JMX 连接管理

### 9.1 本地连接

本地 JVM 可以通过 PlatformMBeanServer 或本地连接机制访问。

本地连接应与目标 JVM 身份绑定。

不能仅依据 PID 判断目标进程身份。

### 9.2 远程连接

远程连接通常采用 JMX RMI Connector。

典型服务地址：

```text
service:jmx:rmi:///jndi/rmi://host:port/jmxrmi
```

远程连接可能涉及：

- RMI Registry Port。
- RMI Server Port。
- RMI Server Hostname。
- TLS。
- Authentication。
- Firewall。
- NAT。
- Container Network。

RMI Registry 端口与实际 RMI Server 端口可能不同。

只配置 Registry 端口不能保证远程连接成功。

### 9.3 网络兼容性

采集器需要处理：

- 动态端口。
- 容器端口映射。
- DNS 解析。
- 主机名与 IP 不一致。
- NAT 地址。
- 防火墙限制。
- 连接中断。
- 远程 JVM 重启。

部署指导应明确远程 JMX 的端口配置和网络要求。

### 9.4 连接生命周期

连接状态：

```text
DISCONNECTED
    ↓
CONNECTING
    ↓
CONNECTED
    ↓
DEGRADED
    ↓
RECONNECTING
    ↓
CONNECTED
```

终止状态：

- CLOSED。
- FAILED。
- CANCELLED。

连接对象应具备明确的所有权和释放机制。

---

## 10. 安全控制

### 10.1 安全原则

远程 JMX 属于高价值管理接口。

不得默认开放无认证远程 JMX。

### 10.2 认证

支持：

- Username / Password。
- JMX Password Authentication。
- 企业安全体系集成。
- 受支持的外部凭据管理。

禁止：

- 明文保存密码。
- 将密码放入进程命令行。
- 将密码写入普通日志。
- 将认证信息写入采集报告。

### 10.3 TLS

远程 JMX 应支持 TLS 连接。

至少覆盖：

- 服务端证书验证。
- 信任库配置。
- 证书有效性检查。
- TLS 配置错误处理。

是否启用双向 TLS，应由部署环境安全策略决定。

### 10.4 最小权限

默认只允许：

- 查询 MBean。
- 读取允许的属性。
- 查询允许的元数据。
- 订阅批准的通知。

默认禁止：

- 修改 MBean 属性。
- 执行任意 MBean Operation。
- 修改 JVM 参数。
- 执行任意 DiagnosticCommand。
- 触发 Heap Dump。

### 10.5 敏感数据脱敏

重点保护：

- JVM InputArguments。
- SystemProperties。
- 应用自定义 MBean。
- 远程连接凭据。
- 自定义 MBean 返回内容。

敏感信息必须在进入普通存储与日志系统之前完成脱敏。

---

## 11. JMX Notification

### 11.1 通知模型

部分 MBean 支持 Notification。

平台可通过 NotificationListener 订阅通知。

统一通知结构：

```text
JmxNotification
├── NotificationType
├── Source
├── SequenceNumber
├── Timestamp
├── Message
├── UserData
└── ReceivedAt
```

### 11.2 通知边界

JMX Notification 不是完整、可靠、持久化的事件日志。

必须考虑：

- 通知丢失。
- 连接中断。
- 重连后不补发。
- SequenceNumber 不连续。
- 服务端时间和客户端接收时间差异。
- UserData 类型不兼容。

### 11.3 使用原则

Notification 可用于辅助状态感知和事件触发。

对于必须完整记录的 JVM 事件，应优先使用 JFR 或其他具备明确事件采集能力的数据源。

---

## 12. 数据时间语义

每次属性采集至少记录：

- RequestStartedAt。
- RequestCompletedAt。
- ObservedAt。
- ReceivedAt。
- CollectionLatency。
- ClockSource。
- TimestampPrecision。

客户端通常无法精确知道服务端属性实际生成时间。

因此：

- ObservedAt 应明确是客户端观测时间还是服务端提供时间。
- 不能将请求完成时间直接解释为属性的精确生成时间。
- 远程 JMX 的网络延迟必须保留。
- 多属性批量读取不能假设所有值具有完全相同的观测时刻。

时间关联的通用规则由 JPA-02-011 定义。

---

## 13. 数据质量管理

### 13.1 质量状态

每个采集结果至少支持：

- VALID。
- PARTIAL。
- UNSUPPORTED。
- PERMISSION_DENIED。
- TIMEOUT。
- CONNECTION_FAILED。
- PARSE_FAILED。
- STALE。
- INVALID_VALUE。
- RESET_DETECTED。

### 13.2 异常值处理

需要识别：

- NaN。
- Infinity。
- 非法负数。
- 未定义的 -1。
- 超出类型范围。
- Counter 负增量。
- 采样间隔异常。
- 数据延迟。
- 属性不存在。

不能将 -1 一律解释为错误；需要根据具体属性定义判断是否表示未定义。

### 13.3 部分成功

同一采样任务中：

- 部分 MBean 成功。
- 部分属性成功。
- 部分属性超时。
- 部分属性不支持。

必须允许部分成功。

不能因为单个属性失败而丢弃整个 JVM 采样结果。

### 13.4 陈旧数据

断线期间不得持续刷新旧值的时间戳。

旧数据可以用于历史展示，但必须标记为 STALE，并显示最后成功采集时间。

---

## 14. 统一数据模型映射

### 14.1 主要实体

JMX 采集数据应映射为：

```text
JmxConnection
JmxMBean
JmxAttribute
JmxCollectionTask
JmxCollectionRecord
JmxObservation
JmxNotification
JmxCapability
JmxDataQuality
```

### 14.2 观测数据结构

```json
{
  "observation_id": "obs-001",
  "jvm_instance_id": "jvm-001",
  "metric_name": "jvm.memory.heap.used",
  "metric_type": "GAUGE",
  "value": 536870912,
  "unit": "By",
  "source": {
    "type": "JMX",
    "object_name": "java.lang:type=Memory",
    "attribute": "HeapMemoryUsage.used"
  },
  "quality": "VALID",
  "observed_at": "2026-11-22T10:00:00Z",
  "received_at": "2026-11-22T10:00:00Z"
}
```

示例仅用于说明数据结构。

### 14.3 来源溯源

每条指标必须保留：

- Collector ID。
- Collector Version。
- JVM Instance ID。
- JMX Connection ID。
- ObjectName。
- Attribute Name。
- 原始数据类型。
- 原始值。
- 标准化值。
- 标准化规则版本。

### 14.4 数据关系

```mermaid
erDiagram
    JVM_INSTANCE ||--o{ JMX_CONNECTION : has
    JMX_CONNECTION ||--o{ JMX_COLLECTION_TASK : executes
    JMX_COLLECTION_TASK ||--o{ JMX_COLLECTION_RECORD : produces
    JMX_CONNECTION ||--o{ JMX_MBEAN : discovers
    JMX_MBEAN ||--o{ JMX_ATTRIBUTE : exposes
    JMX_COLLECTION_RECORD ||--o{ JMX_OBSERVATION : contains
    JMX_COLLECTION_RECORD ||--o{ JMX_NOTIFICATION : receives
```

---

## 15. Rust 技术实现架构

### 15.1 实现决策

JMX 是 Java 平台管理 API，底层远程连接通常涉及 RMI、Java 对象序列化及 Java 类型映射。

本平台采用：

**Rust 核心 + 轻量 Java JMX Bridge。**

不将 Rust 直接实现完整 JMX/RMI 协议作为第一阶段目标。

### 15.2 架构

```mermaid
flowchart TB
    A[Desktop / CLI / Agent Skill]
    B[Rust Collection Core]
    C[JMX Collector Adapter]
    D[Java JMX Bridge]
    E[Local JVM or Remote JMX]
    F[Normalization Pipeline]
    G[Unified Data Store]

    A --> B
    B --> C
    C --> D
    D --> E
    E --> D
    D --> C
    C --> F
    F --> G
```

### 15.3 Java Bridge 职责

Java Bridge 仅负责：

- JMX Connector 创建。
- JMX 连接管理。
- MBean 发现。
- 属性读取。
- CompositeData 解析。
- TabularData 解析。
- Notification 接收。
- 原始数据序列化。
- 异常转换。
- 连接关闭。

不负责：

- 指标分析。
- 性能诊断。
- 数据库持久化。
- 跨域关联。
- 根因推断。
- Agent 规划。

### 15.4 Rust 核心职责

Rust 负责：

- 采集任务调度。
- 采集器生命周期。
- Bridge 进程管理。
- IPC 通信。
- 超时和重试。
- 数据标准化。
- 质量检查。
- 数据持久化。
- 分析引擎对接。
- 资源预算控制。

### 15.5 Bridge 通信协议

建议采用稳定的版本化 IPC 协议。

可选方案：

- JSON Lines。
- MessagePack。
- Protobuf。

第一阶段建议采用 JSON Lines，便于调试和跨语言兼容。

对于高频、大数据量场景，可在后续版本引入 MessagePack 或 Protobuf。

消息示例：

```json
{
  "protocol_version": "1.0",
  "request_id": "req-001",
  "operation": "read_attributes",
  "payload": {
    "object_name": "java.lang:type=Memory",
    "attributes": [
      "HeapMemoryUsage",
      "NonHeapMemoryUsage"
    ]
  }
}
```

响应应包含：

- Request ID。
- Success。
- Result。
- Error Code。
- Error Message。
- Execution Duration。
- Partial Result。
- Protocol Version。

### 15.6 Bridge 进程安全

要求：

1. 使用标准输入输出或受控本地 IPC。
2. 不暴露无必要网络服务。
3. 不在命令行参数中传递密码。
4. 凭据通过受保护的 IPC 通道传递。
5. 退出时清理连接和敏感数据。
6. 限制输出大小。
7. 限制运行时长。
8. 对异常退出执行资源回收。

### 15.7 Java 版本策略

若产品支持 Java 8 作为最低目标环境，Bridge 应使用兼容 Java 8 的字节码基线。

Bridge 不应要求用户安装 Maven 或完整 Java 开发工具链。

产品应提供：

- Bridge JAR。
- Bridge 版本。
- Java Runtime 检测。
- 最低版本验证。
- 启动参数管理。
- 版本兼容检查。

Java Bridge 自身使用的 JDK 版本不应与目标 JVM 的 JDK 版本混为一谈。

---

## 16. SQLite 存储建议

### 16.1 主要数据表

建议建立：

| 表名 | 用途 |
|---|---|
| jmx_connections | JMX 连接配置 |
| jmx_mbeans | MBean 元数据 |
| jmx_attributes | 属性元数据 |
| jmx_capabilities | 能力检测结果 |
| jmx_collection_tasks | 采集任务 |
| jmx_collection_records | 采集记录 |
| jmx_observations | 指标观测 |
| jmx_notifications | 通知事件 |
| jmx_quality_records | 数据质量记录 |

### 16.2 设计原则

- JVMInstance 使用统一身份标识。
- 时间字段统一采用 UTC 时间。
- 指标数值应支持整数和浮点数。
- Counter 原始值必须保留。
- 派生值应与原始值分离。
- 元数据应版本化。
- 高频观测数据应考虑分区归档策略。
- 大型原始响应可使用文件存储，SQLite 保存索引与元数据。

### 16.3 凭据存储

SQLite 不应直接保存明文密码。

连接配置只保存凭据引用：

```text
CredentialReference
```

实际凭据由操作系统安全存储或专门的凭据管理模块负责。

---

## 17. 兼容性要求

### 17.1 JDK 兼容矩阵

| JDK | 支持策略 |
|---|---|
| Java 8 | 基础 JMX 能力 |
| Java 11 | 标准管理接口及能力检测 |
| Java 17 | 标准管理接口及能力检测 |
| Java 21 | 标准管理接口，关注虚拟线程限制 |
| Java 25 | 标准管理接口及新版本能力检测 |

HotSpot 为首要兼容目标。

其他 JVM 实现通过能力检测和适配器扩展支持。

### 17.2 兼容性检测

启动时检测：

- JVM Vendor。
- JVM Version。
- MBeanServer 可用性。
- 标准 MBean。
- 扩展 MBean。
- 属性支持情况。
- 线程 CPU 时间能力。
- 远程连接能力。
- TLS 能力。

不能仅根据 JDK 版本字符串推断所有能力。

---

## 18. 故障处理

| 故障 | 处理策略 |
|---|---|
| JMX 连接失败 | 标记连接失败并退避重试 |
| 认证失败 | 停止重试或采用受控重试策略 |
| TLS 失败 | 提供证书与协议诊断信息 |
| MBean 不存在 | 标记 Unsupported 或 Not Found |
| 属性不存在 | 更新元数据缓存 |
| 属性读取超时 | 记录 Timeout |
| CompositeData 解析失败 | 保留原始错误与部分结果 |
| JVM 重启 | 重新绑定新的 JVMInstance |
| Counter 重置 | 重新建立差分基线 |
| Bridge 崩溃 | 回收资源并按策略重启 |
| 连接中断 | 标记数据陈旧并尝试恢复 |

---

## 19. 测试与验收

### 19.1 功能测试

- 标准 MBean 发现。
- MBean 元数据读取。
- 属性读取。
- CompositeData 解析。
- TabularData 解析。
- 动态 MBean 注册与注销。
- Notification 订阅。
- Counter 差分。
- 指标标准化。
- 部分采集成功。

### 19.2 连接测试

- 本地连接。
- 远程 RMI 连接。
- 认证连接。
- TLS 连接。
- 网络中断。
- JVM 重启。
- RMI 双端口。
- 容器端口映射。

### 19.3 兼容性测试

覆盖：

- Java 8。
- Java 11。
- Java 17。
- Java 21。
- Java 25。
- 不同 HotSpot 发行版。
- 其他可支持 JVM。

### 19.4 安全测试

- 无认证连接拒绝。
- TLS 证书校验。
- 凭据脱敏。
- 只读访问限制。
- 非授权 Operation 拒绝。
- 敏感属性脱敏。
- Bridge 异常退出资源清理。

### 19.5 性能测试

验证：

- 不同采样频率下的目标 JVM 开销。
- 不同 MBean 数量下的发现开销。
- 大量线程信息读取开销。
- CompositeData 序列化开销。
- 远程网络延迟影响。
- Bridge 进程资源消耗。
- 高并发采集任务背压。

### 19.6 验收标准

1. 支持标准 Platform MBeans 发现和采集。
2. 支持 JMX 本地及远程连接。
3. 支持 Java 8、11、17、21、25 的基础能力检测。
4. 支持核心 JVM 指标统一映射。
5. 支持累计指标差分与重置识别。
6. 支持 CompositeData 和 TabularData 解析。
7. 支持连接失败、超时和部分成功。
8. 支持凭据保护和敏感信息脱敏。
9. 不将 JMX 采集能力误认为完整 Profiling 能力。
10. Rust 核心与 Java Bridge 通过版本化协议稳定通信。
11. 所有指标保留数据来源和质量信息。
12. 采集器不在未授权情况下执行可能改变 JVM 行为的操作。

---

## 20. 与其他规范的关系

| 规范 | 关系 |
|---|---|
| JPA-03-001 | 继承统一采集任务、生命周期和数据接入机制 |
| JPA-03-003 | JFR 提供更细粒度的 JVM 事件与运行时观测 |
| JPA-03-004 | Attach 负责受控的动态诊断接入 |
| JPA-03-005 | JVMTI 提供更底层的 JVM 运行时接口 |
| JPA-03-006 | CPU Profiler 负责 CPU 与调用栈采样 |
| JPA-04-001 | 统一事件与指标处理 |
| JPA-04-006 | GC 分析引擎消费 GC 指标及其他 GC 数据源 |
| JPA-04-007 | 线程与锁分析引擎消费线程相关观测 |
| JPA-05-007 | 生产环境安全控制 |
| JPA-05-008 | 诊断操作审计 |

JMX 负责运行时管理信息采集，不承担完整性能分析和根因诊断职责。

---

## 21. 版本演进

### V1.0

- 标准 Platform MBeans。
- HotSpot 常见扩展 MBean。
- 本地和远程连接。
- 指标标准化。
- Java Bridge。
- 基础安全控制。
- SQLite 持久化。

### V1.1

- 应用自定义 MBean 选择性采集。
- 更完善的 Notification 管理。
- 动态 MBean 发现优化。
- 远程连接管理增强。

### V1.2

- 更丰富的 JVM 厂商适配。
- 容器 CPU 与内存约束关联。
- 采样策略自适应。
- 高吞吐 IPC 优化。

### V2.0

- JMX 与 JFR、CPU Profile、Trace 的跨源关联。
- 智能采样策略。
- 基于历史数据的异常识别。
- 统一运行时诊断编排。

---

## 22. 规范总结

JMX 是 JVM 性能分析平台的重要基础数据源，适合持续采集 JVM 运行状态、内存、GC、线程、类加载和 CPU 等管理指标。

本规范确定以下关键架构决策：

1. 标准 MBean 优先，扩展 MBean 通过能力检测支持。
2. Rust 承担采集核心、数据标准化和持久化。
3. Java Bridge 使用标准 JMX API 处理 Java 管理接口。
4. Counter 与 Gauge 必须区分。
5. 远程 JMX 必须实施认证、TLS 和最小权限。
6. Notification 不作为完整可靠事件日志。
7. JMX 不替代 JFR、Profiler、Heap Dump 和 GC Log。
8. 所有采集数据必须保留来源、时间和质量信息。
9. 任何可能改变 JVM 行为的管理操作必须进入独立授权和审计流程。

**本规范确立了平台 JMX 数据采集的技术契约，为后续 JFR、Attach、Profiler 等采集器提供统一接入基础。**