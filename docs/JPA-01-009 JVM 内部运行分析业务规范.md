# JPA-01-009 JVM 内部运行分析业务规范

| 属性 | 内容 |
|---|---|
| 规范编号 | JPA-01-009 |
| 规范名称 | JVM 内部运行分析业务规范 |
| 所属系列 | JPA-01 业务架构 |
| 对应能力域 | PFM-09 JVM 内部分析 |
| 版本 | V1.0 |
| 状态 | 初稿 |
| 上游规范 | JPA-00 产品定义与总体规划、JPA-01-001 业务能力架构规范 |
| 关联规范 | JPA-01-002 JVM 性能监控、JPA-01-003 CPU 性能分析、JPA-01-004 内存分析、JPA-01-005 GC 分析、JPA-01-007 方法性能分析 |
| 下游规范 | JPA-02-009、JPA-02-011、JPA-03-003、JPA-04-010 |

---

## 1. 编写目的

### 1.1 目的

本文定义 Java Performance Intelligence Platform 的 JVM 内部运行分析业务能力，建立 JVM 内部运行状态、运行时事件、内部线程、编译活动、类加载活动和全局运行协调行为的分析语义。

平台不仅需要分析 Java 应用自身的性能行为，还需要能够分析 JVM 运行时机制对应用性能产生的影响。

典型问题包括：

1. JVM 为什么频繁执行 Safepoint？
2. Safepoint 停顿时间是否影响请求延迟？
3. JVM 是否存在长时间 VM Operation？
4. JIT 编译是否发生异常或退化？
5. Code Cache 是否接近耗尽？
6. 类加载和类卸载是否异常？
7. JVM 内部线程是否占用过多 CPU？
8. 是否存在频繁 Deoptimization？
9. 是否发生大量动态类生成？
10. JVM 内部事件与应用 CPU、GC、线程和请求延迟之间是否存在关联？

### 1.2 核心定位

PFM-09 负责分析 JVM 运行时自身的内部机制。

重点关注：

- JIT 编译。
- 代码缓存。
- 类加载与类卸载。
- Safepoint。
- VM Operation。
- JVM 内部线程。
- JVM 内部事件。
- 运行时内部状态。
- JVM 本地运行时组件。
- JVM 内部性能异常。

PFM-09 与其他能力域的区别：

| 能力域 | 主要关注对象 |
|---|---|
| PFM-01 | JVM 整体运行状态 |
| PFM-02 | CPU 执行行为 |
| PFM-03 | JVM 内存及对象 |
| PFM-04 | GC 行为 |
| PFM-05 | Java 线程 |
| PFM-06 | 锁竞争 |
| PFM-07 | Java 方法 |
| PFM-08 | 请求与调用链 |
| PFM-09 | JVM 自身内部运行机制 |

### 1.3 适用范围

- HotSpot JVM 内部运行分析。
- JIT 编译分析。
- Code Cache 分析。
- 类加载与卸载分析。
- Safepoint 分析。
- VM Operation 分析。
- JVM 内部线程分析。
- JVM 内部事件分析。
- JVM 运行时状态关联。
- JVM 内部异常和性能退化分析。

### 1.4 不适用范围

本文不定义：

- JVM 源码级调试器。
- JVM 虚拟机实现本身。
- JIT 编译器开发工具。
- GC 算法实现。
- Java 字节码静态分析。
- Native 代码反汇编器。
- 完整操作系统内核分析工具。
- JVM 内部数据结构的全部实现细节。

这些能力应由专门工具或后续技术规范承担。

---

## 2. 术语与定义

| 术语 | 定义 |
|---|---|
| JVM Runtime | Java 虚拟机运行时 |
| HotSpot | OpenJDK 主流 JVM 实现 |
| JIT | Just-In-Time Compiler，即时编译器 |
| C1 | HotSpot 客户端编译器 |
| C2 | HotSpot 优化编译器 |
| Tiered Compilation | 分层编译 |
| Code Cache | 存放 JIT 编译代码的内存区域 |
| Compilation Event | JIT 编译事件 |
| Deoptimization | 已优化代码失效或回退执行 |
| Inlining | 方法内联优化 |
| Safepoint | JVM 协调线程进入安全状态的机制 |
| Safepoint Pause | Safepoint 协调过程中的暂停区间 |
| VM Operation | 由 JVM 执行的内部操作 |
| VM Thread | 执行 VM Operation 等内部任务的 JVM 线程 |
| Compiler Thread | JIT 编译线程 |
| GC Thread | 垃圾回收线程 |
| Service Thread | JVM 内部服务线程 |
| Class Loading | 类加载过程 |
| Class Unloading | 类卸载过程 |
| Class Redefinition | 类重定义 |
| Class Retransformation | 类重新转换 |
| Metaspace | 类元数据存储区域 |
| Runtime Event | JVM 内部运行时事件 |
| JVM Internal State | JVM 内部运行状态 |
| JFR | Java Flight Recorder |
| Native Memory | JVM 使用的本地内存 |

---

## 3. 业务设计原则

### 3.1 JVM 实现差异原则

JVM 内部运行机制存在实现差异。

平台应优先支持 HotSpot，并通过适配层管理不同 JDK 版本的事件和指标差异。

不能将 HotSpot 专有行为视为所有 JVM 的通用规范。

### 3.2 内部机制可观测原则

优先使用 JFR、JMX、GC 日志和 JVM 提供的诊断接口获取内部运行数据。

不应默认依赖 JVM 私有数据结构或不稳定的内部接口。

### 3.3 事件语义优先原则

内部事件必须保留：

- 事件名称。
- 事件时间。
- 持续时间。
- 事件来源。
- JVM 版本。
- 事件参数。
- 数据完整性。
- 事件精度。

### 3.4 关联证据原则

Safepoint、JIT、类加载和 JVM 内部线程事件可能与应用性能异常同时发生，但时间重叠并不直接证明因果关系。

必须结合事件持续时间、线程行为、应用请求和资源指标分析。

### 3.5 版本兼容原则

不同 JDK 版本的 JFR 事件、JMX 指标、日志格式和诊断参数可能发生变化。

平台必须建立 JVM 版本能力矩阵。

---

## 4. JVM 内部分析业务架构

### 4.1 总体架构

```mermaid
flowchart TD
    A[JFR Runtime Events] --> D[Runtime Data Ingestion]
    B[JMX Runtime Metrics] --> D
    C[GC and JVM Logs] --> D
    E[Diagnostic Interfaces] --> D
    D --> F[Runtime Event Normalization]
    F --> G[JVM Runtime Model]
    G --> H[JIT Analysis]
    G --> I[Code Cache Analysis]
    G --> J[Class Loading Analysis]
    G --> K[Safepoint Analysis]
    G --> L[VM Operation Analysis]
    G --> M[Internal Thread Analysis]
    H --> N[Runtime Diagnosis]
    I --> N
    J --> N
    K --> N
    L --> N
    M --> N
    N --> O[Cross-domain Correlation]
    O --> P[Evidence and Report]
```

### 4.2 业务处理阶段

| 阶段 | 业务职责 | 输出 |
|---|---|---|
| 数据采集 | 获取 JVM 内部事件和指标 | 原始数据 |
| 数据标准化 | 统一事件和指标语义 | Runtime Event |
| JVM 识别 | 识别 JVM 实例和版本 | Runtime Identity |
| 内部机制分析 | 分析 JIT、Safepoint 等行为 | Runtime Analysis |
| 状态分析 | 分析内部组件状态 | Runtime State |
| 异常识别 | 识别内部运行异常 | Findings |
| 跨域关联 | 关联 CPU、GC、线程和 Trace | Correlation |
| 诊断输出 | 形成诊断证据 | Report |

---

## 5. PFM-09 能力架构

### 5.1 能力树

```text
PFM-09 JVM 内部运行分析
├── 09.01 JVM 内部状态分析
│   ├── Runtime State
│   ├── JVM Component State
│   ├── Internal Resource State
│   └── Runtime Event Overview
│
├── 09.02 JIT 编译分析
│   ├── Compilation Event
│   ├── Compilation Duration
│   ├── Compilation Level
│   ├── Compilation Failure
│   ├── Deoptimization
│   └── Inlining
│
├── 09.03 Code Cache 分析
│   ├── Code Cache Usage
│   ├── Code Cache Capacity
│   ├── Code Cache Segments
│   ├── Code Cache Flush
│   └── Code Cache Exhaustion
│
├── 09.04 类加载分析
│   ├── Class Loading
│   ├── Class Unloading
│   ├── Class Redefinition
│   ├── Class Retransformation
│   ├── Class Loader Statistics
│   └── Dynamic Class Generation
│
├── 09.05 Safepoint 分析
│   ├── Safepoint Request
│   ├── Time To Safepoint
│   ├── Safepoint Duration
│   ├── Safepoint Frequency
│   └── Safepoint Reason
│
├── 09.06 VM Operation 分析
│   ├── VM Operation Type
│   ├── VM Operation Duration
│   ├── VM Operation Frequency
│   ├── VM Thread Activity
│   └── Long-running VM Operation
│
├── 09.07 JVM 内部线程分析
│   ├── Compiler Threads
│   ├── GC Threads
│   ├── VM Thread
│   ├── Service Threads
│   └── Internal Thread CPU
│
├── 09.08 JVM 内部事件分析
│   ├── Runtime Event
│   ├── Event Timeline
│   ├── Event Correlation
│   └── Event Anomaly
│
└── 09.09 JVM 内部性能诊断
    ├── JIT Regression
    ├── Code Cache Pressure
    ├── Safepoint Anomaly
    ├── Class Loading Anomaly
    ├── VM Operation Anomaly
    └── Runtime Performance Impact
```

---

## 6. JVM 内部状态分析

### 6.1 分析目标

建立 JVM 内部运行状态的统一视图。

### 6.2 状态范围

- JVM 运行阶段。
- JIT 编译状态。
- Code Cache 状态。
- 类加载状态。
- Metaspace 状态。
- Safepoint 状态。
- VM Operation 状态。
- 内部线程状态。
- JVM 内部事件活动状态。

### 6.3 状态模型

```text
runtime_state_id
jvm_instance_id
component_type
component_name
state
value
unit
timestamp
source
version
```

### 6.4 状态历史

支持：

- 当前状态。
- 历史状态。
- 状态变化。
- 状态持续时间。
- 状态异常区间。
- 组件间状态关联。

### 6.5 版本能力矩阵

平台应记录不同 JDK 版本对下列能力的支持情况：

| 能力 | Java 8 | Java 11 | Java 17 | Java 21 | Java 25 |
|---|---|---|---|---|---|
| JFR | 支持，需考虑发行版差异 | 支持 | 支持 | 支持 | 支持 |
| JMX | 支持 | 支持 | 支持 | 支持 | 支持 |
| JIT 事件 | 依赖事件配置和发行版 | 依赖事件配置 | 依赖事件配置 | 依赖事件配置 | 依赖事件配置 |
| Safepoint 事件 | 数据源相关 | 数据源相关 | 数据源相关 | 数据源相关 | 数据源相关 |
| 类加载事件 | 支持程度依赖数据源 | 支持 | 支持 | 支持 | 支持 |
| 内部线程分析 | 依赖接口 | 依赖接口 | 依赖接口 | 依赖接口 | 依赖接口 |

该表是业务规划层面的能力方向，不代表所有发行版和配置都提供完全相同的事件集合。实际支持情况必须通过运行时能力探测确认。

---

## 7. JIT 编译分析

### 7.1 分析目标

分析 JVM 即时编译活动及其对应用性能的影响。

### 7.2 核心能力

- 编译事件统计。
- 编译方法识别。
- 编译级别识别。
- 编译耗时分析。
- 编译线程活动。
- 编译失败分析。
- Deoptimization 分析。
- 方法内联事件分析。
- 编译活动趋势分析。

### 7.3 编译事件模型

```text
compilation_event_id
jvm_instance_id
method_id
compile_id
compile_level
compiler_type
start_time
end_time
duration
compile_success
failure_reason
thread_id
source
```

### 7.4 编译级别

HotSpot 分层编译环境中，常见执行和编译层级包括：

- 解释执行。
- C1 编译。
- C1 带 Profiling 的编译层级。
- C2 优化编译。

具体层级解释应依据对应 JVM 版本和事件定义。

### 7.5 编译性能分析

支持：

- 编译次数。
- 编译总耗时。
- 单次编译耗时。
- 编译方法分布。
- 编译队列相关活动（数据源支持时）。
- 编译线程 CPU 消耗。
- 编译失败次数。
- 编译活动峰值。

### 7.6 Deoptimization 分析

重点识别：

- Deoptimization 次数。
- 触发原因。
- 相关方法。
- 发生时间。
- 重新编译活动。
- 对应用执行行为的影响。

不能仅凭 Deoptimization 事件就判定应用性能退化。

应结合后续编译、CPU Profile 和方法执行数据进行验证。

### 7.7 内联分析

支持：

- 内联方法识别。
- 内联调用者识别。
- 内联深度（来源支持时）。
- 内联失败原因（来源支持时）。
- 内联与 Profile 栈关联。

JIT 内联会改变方法在运行时栈中的呈现方式，分析时必须保留原始观测和恢复信息的来源。

---

## 8. Code Cache 分析

### 8.1 分析目标

分析 JIT 编译代码缓存的容量、使用和压力情况。

### 8.2 核心指标

| 指标 | 说明 |
|---|---|
| Code Cache Capacity | 代码缓存容量 |
| Code Cache Used | 已使用容量 |
| Code Cache Free | 剩余容量 |
| Code Cache Usage Ratio | 使用率 |
| Code Cache Flush Count | 缓存清理事件数量 |
| Code Cache Full Event | 缓存耗尽或接近耗尽事件 |
| Segmented Usage | 分段使用情况，若支持 |

### 8.3 分析内容

- Code Cache 使用趋势。
- 使用率变化。
- 分段容量分布。
- Code Cache Flush。
- 编译活动与缓存使用关联。
- Code Cache 压力异常。

### 8.4 异常识别

重点识别：

- 使用率持续增长。
- 可用容量持续下降。
- Code Cache Flush 频繁。
- 编译活动受缓存压力影响。
- Code Cache 接近耗尽。

### 8.5 诊断边界

Code Cache 使用率较高不必然表示性能异常。

应结合编译失败、清理事件、编译活动和应用性能变化进行判断。

---

## 9. 类加载与卸载分析

### 9.1 分析目标

识别类加载、类卸载和类定义变化行为。

### 9.2 核心能力

- 类加载数量分析。
- 类卸载数量分析。
- 类加载速率。
- 类加载耗时。
- ClassLoader 数量。
- ClassLoader 类型分布。
- 动态类生成分析。
- 类重定义与重新转换事件分析。

### 9.3 核心指标

| 指标 | 说明 |
|---|---|
| Loaded Class Count | 当前已加载类数量 |
| Total Loaded Class Count | 累计加载类数量 |
| Unloaded Class Count | 累计卸载类数量 |
| Class Loading Rate | 类加载速率 |
| Class Unloading Rate | 类卸载速率 |
| ClassLoader Count | 类加载器数量 |
| Class Metadata Usage | 类元数据使用情况 |

### 9.4 类加载异常

重点识别：

- 类加载数量异常增长。
- 类加载速率异常。
- ClassLoader 数量持续增长。
- 动态生成类数量异常。
- 类卸载异常减少。
- 类元数据占用持续增长。

### 9.5 类加载器关联

类加载分析应关联：

- ClassLoader 身份。
- 类定义。
- 类加载来源。
- JVM 实例。
- 类加载时间。
- 类卸载时间。
- 方法身份。

### 9.6 类加载与内存分析

PFM-09 关注类加载行为。

PFM-03 关注 Metaspace 和相关内存占用。

两者需要结合分析：

- 类数量增长是否伴随 Metaspace 增长。
- ClassLoader 是否持续存活。
- 类卸载是否正常发生。
- 是否存在类加载器生命周期异常。

不能仅凭类数量增长就断言 ClassLoader 泄漏。

---

## 10. Safepoint 分析

### 10.1 分析目标

分析 JVM 请求线程进入 Safepoint 的协调行为及其对应用运行的影响。

### 10.2 核心概念

Safepoint 是 JVM 为执行某些全局协调操作而要求相关 Java 线程进入安全状态的机制。

需要区分：

- Safepoint 请求。
- 线程到达 Safepoint 的协调过程。
- Safepoint 停顿区间。
- Safepoint 结束与线程恢复。

不能将所有 Safepoint 时间简单等同于 GC 暂停时间。

### 10.3 核心指标

| 指标 | 说明 |
|---|---|
| Safepoint Count | Safepoint 次数 |
| Time To Safepoint | 等待线程到达安全点的时间 |
| Safepoint Duration | Safepoint 停顿区间 |
| Average Duration | 平均停顿时间 |
| Maximum Duration | 最大停顿时间 |
| Safepoint Frequency | 单位时间发生次数 |
| Safepoint Reason | 触发原因，来源支持时 |

### 10.4 分析能力

- Safepoint 事件时间线。
- Safepoint 频率分析。
- 停顿时间分布。
- 长时间 Safepoint 识别。
- Time To Safepoint 分析。
- Safepoint 原因分类。
- Safepoint 与 GC 关联。
- Safepoint 与请求延迟关联。

### 10.5 长时间 Safepoint

分析应区分：

1. 请求 Safepoint 到线程全部到达的协调耗时。
2. JVM 在 Safepoint 状态下执行内部操作的时间。
3. 相关事件记录的总时间范围。

不同数据源对这些阶段的定义可能不同。

报告必须保留原始事件字段和统计口径，避免将不同口径的时间混为一谈。

### 10.6 典型异常

- Safepoint 频率异常升高。
- Time To Safepoint 持续增长。
- Safepoint 持续时间异常。
- 非预期的 Safepoint 活动。
- Safepoint 与请求延迟异常同步出现。

---

## 11. VM Operation 分析

### 11.1 分析目标

分析 JVM 内部执行的 VM Operation 及其运行开销。

### 11.2 核心能力

- VM Operation 类型识别。
- VM Operation 次数。
- VM Operation 持续时间。
- VM Operation 时间分布。
- VM Thread 活动。
- 长时间 VM Operation 识别。
- VM Operation 与 Safepoint 关联。

### 11.3 事件模型

```text
vm_operation_id
jvm_instance_id
operation_name
start_time
end_time
duration
thread_id
safepoint_related
source
```

### 11.4 分析场景

- 长时间 VM Operation。
- 高频 VM Operation。
- 非预期 VM Operation。
- VM Thread CPU 异常。
- VM Operation 与 Safepoint 的关系。
- VM Operation 与应用延迟的关系。

### 11.5 诊断边界

不是所有 VM Operation 都会产生相同的线程暂停行为。

平台必须根据实际事件语义判断其影响范围，不能将全部 VM Operation 直接解释为全局停顿。

---

## 12. JVM 内部线程分析

### 12.1 分析目标

识别 JVM 内部线程的运行行为和资源消耗。

### 12.2 线程类别

- VM Thread。
- Compiler Thread。
- GC Thread。
- Service Thread。
- Reference Handler 等运行时相关线程。
- JFR 相关线程。
- 其他 JVM 内部线程。

线程分类应根据 JVM 版本和实际线程名称、属性及事件来源确定。

### 12.3 核心指标

| 指标 | 说明 |
|---|---|
| Thread Count | 内部线程数量 |
| CPU Time | 内部线程 CPU 时间 |
| CPU Usage | 内部线程 CPU 使用情况 |
| State | 线程状态 |
| Blocked Duration | 可观测阻塞时间 |
| Wait Duration | 可观测等待时间 |
| Thread Start Count | 线程启动数量 |

### 12.4 分析能力

- JVM 内部线程列表。
- 线程类别统计。
- 内部线程 CPU 排名。
- 线程状态分析。
- 线程活动趋势。
- 内部线程与运行时事件关联。

### 12.5 分析限制

部分 JVM 内部线程可能使用 Native 代码执行工作。

线程栈可能不完整，线程名称也可能随版本变化。

平台必须标注线程分类依据和栈信息可用性。

---

## 13. JVM 内部事件分析

### 13.1 分析目标

建立统一的 JVM 内部事件时间线。

### 13.2 事件类型

- JIT Compilation。
- Deoptimization。
- Class Loading。
- Class Unloading。
- Safepoint。
- VM Operation。
- Code Cache Event。
- JVM Thread Event。
- Runtime Configuration Event。
- 其他可识别的 JVM 内部事件。

### 13.3 事件模型

```text
runtime_event_id
jvm_instance_id
event_type
event_name
start_time
end_time
duration
event_attributes
source
source_version
confidence
```

### 13.4 时间线

平台应支持按时间顺序展示：

- JVM 内部事件。
- GC 事件。
- CPU Profile 区间。
- 应用方法执行。
- Trace Span。
- 线程状态变化。

### 13.5 事件关联

支持：

- 事件与事件关联。
- 事件与 JVM 组件关联。
- 事件与线程关联。
- 事件与方法关联。
- 事件与 Trace 关联。
- 事件与性能异常关联。

关联结果必须区分直接证据和时间相关性。

---

## 14. JVM 内部性能诊断

### 14.1 诊断目标

根据 JVM 内部事件和状态识别可能影响应用性能的运行时异常。

### 14.2 诊断类型

| 类型 | 典型现象 |
|---|---|
| JIT Regression | 编译活动或执行行为发生异常变化 |
| Code Cache Pressure | Code Cache 使用压力 |
| Safepoint Anomaly | Safepoint 频率或耗时异常 |
| VM Operation Anomaly | VM Operation 持续时间异常 |
| Class Loading Anomaly | 类加载行为异常 |
| Class Unloading Anomaly | 类卸载行为异常 |
| Internal Thread CPU Anomaly | JVM 内部线程 CPU 异常 |
| Runtime Event Anomaly | JVM 内部事件异常变化 |

### 14.3 诊断证据

每个 Finding 应包含：

- JVM 实例。
- JVM 版本。
- 事件时间范围。
- 相关内部组件。
- 关键事件。
- 指标变化。
- 对照基线。
- 相关应用性能指标。
- 数据来源。
- 证据完整性。
- 置信度。

### 14.4 诊断结论分级

- Confirmed：有直接事件和明确机制证据支持。
- Strong Candidate：存在较强关联证据，但因果关系仍需验证。
- Candidate：存在异常或时间相关性。
- Informational：仅提供运行时状态信息。

不能仅凭时间重叠判定 JVM 内部事件是应用性能问题的根因。

---

## 15. 与其他能力域的关系

### 15.1 与 JVM 监控

PFM-01 提供 JVM 整体运行指标。

PFM-09 深入分析 JVM 内部机制。

### 15.2 与 CPU 分析

PFM-02 提供 CPU Profile。

PFM-09 关联 Compiler Thread、VM Thread 和其他内部线程的 CPU 行为。

### 15.3 与内存分析

PFM-03 提供 Heap、Metaspace 和 Native Memory 分析。

PFM-09 提供类加载、Code Cache 等内部运行行为。

### 15.4 与 GC 分析

PFM-04 负责 GC 事件和回收行为。

PFM-09 负责 Safepoint、VM Operation 等 JVM 内部协调行为。

GC 事件和 Safepoint 事件可能关联，但不应合并成同一个概念。

### 15.5 与线程分析

PFM-05 负责应用线程和虚拟线程分析。

PFM-09 重点分析 JVM 内部线程。

两者需要统一线程身份和时间语义。

### 15.6 与方法分析

PFM-07 负责 Java 方法执行行为。

PFM-09 负责 JIT 编译、内联、Deoptimization 等影响方法执行形态的 JVM 机制。

---

## 16. 典型业务场景

### 16.1 Safepoint 停顿异常

1. 查询 Safepoint 事件。
2. 分析发生频率。
3. 分析 Time To Safepoint。
4. 分析停顿区间。
5. 识别触发原因。
6. 关联 GC 和 VM Operation。
7. 对照请求延迟。
8. 输出 Safepoint 异常报告。

### 16.2 JIT 编译异常

1. 查询编译事件。
2. 识别编译频率和耗时。
3. 分析编译级别。
4. 检查编译失败。
5. 检查 Deoptimization。
6. 关联方法 CPU Profile。
7. 评估应用执行成本变化。

### 16.3 Code Cache 压力

1. 查询 Code Cache 使用率。
2. 分析容量变化。
3. 检查 Flush 事件。
4. 关联 JIT 编译活动。
5. 检查编译失败或受限情况。
6. 输出缓存压力候选。

### 16.4 类加载异常

1. 分析类加载速率。
2. 分析类卸载速率。
3. 识别 ClassLoader 增长。
4. 关联 Metaspace。
5. 识别动态类生成。
6. 检查类卸载行为。
7. 输出类加载异常候选。

### 16.5 JVM 内部线程 CPU 异常

1. 查询 JVM 内部线程。
2. 识别 CPU 高消耗线程。
3. 分析线程类型。
4. 查看可用线程栈。
5. 关联 JIT、GC 或其他内部事件。
6. 评估对应用 CPU 的影响。

---

## 17. 产品形态映射

### 17.1 Desktop

JVM 内部分析工作台包括：

- JVM 内部状态总览。
- JIT 编译分析。
- Deoptimization 分析。
- Code Cache 分析。
- 类加载分析。
- Safepoint 时间线。
- VM Operation 分析。
- JVM 内部线程分析。
- JVM 内部事件时间线。
- JVM 内部异常列表。
- 跨域关联分析。

### 17.2 CLI

建议命令：

```bash
# JVM 内部状态
jpa runtime overview --target <jvm>

# JIT 编译分析
jpa runtime jit --input <recording>

# Deoptimization 分析
jpa runtime deopt --input <recording>

# Code Cache 分析
jpa runtime code-cache --input <recording>

# 类加载分析
jpa runtime class-loading --input <recording>

# Safepoint 分析
jpa runtime safepoint --input <recording>

# VM Operation 分析
jpa runtime vm-operation --input <recording>

# JVM 内部线程
jpa runtime threads --input <recording>

# JVM 内部事件
jpa runtime events --input <recording>

# JVM 内部诊断
jpa runtime diagnose --input <recording>
```

实际命令语法由 JPA-06-002 统一定义。

### 17.3 Agent Skill

Agent Skill 应支持：

- 分析 JVM Safepoint 异常。
- 检查 JIT 编译活动。
- 分析 Code Cache 压力。
- 分析类加载和类卸载。
- 定位 VM Operation 异常。
- 识别 JVM 内部线程 CPU 热点。
- 关联 JVM 内部事件与应用性能问题。
- 生成 JVM 运行时诊断报告。

Agent 必须展示：

- JVM 版本。
- 事件来源。
- 统计口径。
- 事件时间范围。
- 相关运行时组件。
- 证据和置信度。
- 诊断限制。
- 后续验证步骤。

---

## 18. 安全与运行开销

### 18.1 数据采集原则

优先使用：

- JFR。
- JMX。
- JVM 日志。
- 标准诊断接口。

对可能产生明显开销的内部诊断操作，应进行风险评估。

### 18.2 诊断权限

以下操作应受到权限和审计控制：

- 动态开启高频事件。
- 修改 JFR 配置。
- 修改 JVM 诊断参数。
- 触发高开销运行时检查。
- 执行可能导致停顿的诊断操作。

### 18.3 运行环境保护

必须支持：

- 采集持续时间限制。
- 事件数量限制。
- 文件大小限制。
- 采集开销监控。
- 任务取消。
- 采集失败保护。
- 诊断操作审计。

---

## 19. JVM 内部分析报告

### 19.1 报告结构

```text
JVM Runtime Analysis Report
├── 1. JVM Overview
│   ├── JVM Version
│   ├── Runtime Configuration
│   └── Analysis Period
│
├── 2. Runtime State
│   ├── Component State
│   └── Runtime Metrics
│
├── 3. JIT Analysis
│   ├── Compilation
│   ├── Deoptimization
│   └── Inlining
│
├── 4. Code Cache
│   ├── Capacity
│   ├── Usage
│   └── Flush Events
│
├── 5. Class Loading
│   ├── Loaded Classes
│   ├── Unloaded Classes
│   └── ClassLoader
│
├── 6. Safepoint
│   ├── Frequency
│   ├── Duration
│   └── Reasons
│
├── 7. VM Operation
│   ├── Operation Types
│   ├── Duration
│   └── Anomalies
│
├── 8. Internal Threads
│   ├── Thread Overview
│   └── CPU Usage
│
├── 9. Runtime Event Timeline
│
├── 10. Cross-domain Correlation
│
├── 11. Findings
│
└── 12. Recommendations
```

### 19.2 诊断结果模型

```text
runtime_finding_id
jvm_instance_id
runtime_component
finding_type
severity
title
description
time_range
related_events
related_threads
related_methods
related_gc_events
related_trace_ids
metrics
baseline
evidence
data_sources
confidence
limitations
recommendations
verification_steps
```

---

## 20. 验收标准

### 20.1 JVM 内部状态

- 能够识别 JVM 版本。
- 能够识别可观测的内部组件。
- 能够展示内部状态和历史变化。
- 能够标记事件来源和支持范围。

### 20.2 JIT 和 Code Cache

- 能够分析编译事件。
- 能够识别编译级别。
- 能够分析 Deoptimization。
- 能够分析 Code Cache 使用情况。
- 能够关联编译事件与方法。

### 20.3 类加载

- 能够分析类加载和卸载。
- 能够识别 ClassLoader。
- 能够分析类加载趋势。
- 能够关联 Metaspace。
- 能够标记动态类生成相关事件。

### 20.4 Safepoint 和 VM Operation

- 能够识别 Safepoint 事件。
- 能够区分协调等待和停顿时间（数据源支持时）。
- 能够分析 VM Operation。
- 能够关联内部线程。
- 能够展示事件时间线。

### 20.5 内部线程

- 能够识别可观测 JVM 内部线程。
- 能够分析线程 CPU。
- 能够展示可用线程状态和栈。
- 能够说明线程分类依据。

### 20.6 诊断与安全

- 能够识别 JVM 内部异常候选。
- 能够展示诊断证据。
- 能够说明关联置信度。
- 能够控制采集开销。
- 能够记录诊断操作。

---

## 21. 与其他规范的关系

| 规范编号 | 规范名称 | 关系 |
|---|---|---|
| JPA-01-001 | 业务能力架构规范 | 总体能力依据 |
| JPA-01-002 | JVM 性能监控业务规范 | JVM 整体状态 |
| JPA-01-003 | CPU 性能分析业务规范 | 内部线程 CPU 数据 |
| JPA-01-004 | 内存分析业务规范 | Metaspace 与 Native Memory |
| JPA-01-005 | GC 分析业务规范 | GC 与 Safepoint 关联 |
| JPA-01-006 | 线程与锁分析业务规范 | JVM 内部线程关联 |
| JPA-01-007 | 方法性能分析业务规范 | JIT 与方法执行关联 |
| JPA-02-009 | JVM 事件本体规范 | JVM 内部事件语义 |
| JPA-02-011 | 时间与关联语义规范 | 事件时间与关联语义 |
| JPA-03-003 | JFR 采集规范 | JVM 内部事件采集 |
| JPA-04-010 | JVM 内部机制分析规范 | JVM 内部分析引擎 |
| JPA-05-001 | 在线诊断规范 | 在线 JVM 诊断 |

### 21.1 规范职责边界

本规范定义：

- JVM 内部分析业务范围。
- JIT 和 Code Cache 分析能力。
- 类加载与卸载分析。
- Safepoint 和 VM Operation 分析。
- JVM 内部线程分析。
- JVM 内部事件分析。
- JVM 内部性能诊断场景。

后续规范定义：

- JPA-02：JVM 内部事件和运行时本体。
- JPA-03：JFR、JMX 和其他内部事件采集。
- JPA-04：JVM 内部机制分析算法。
- JPA-05：在线运行时诊断。
- JPA-06：内部运行分析工作台。
- JPA-07：Rust 运行时分析引擎实现。

---

## 22. 结论

PFM-09 将 JVM 自身作为独立的性能分析对象。

通过对 JIT、Code Cache、类加载、Safepoint、VM Operation 和 JVM 内部线程的分析，平台能够从 JVM 内部运行机制层面解释应用性能变化。

必须特别注意：

1. JVM 内部事件具有版本和实现差异。
2. JIT 编译活动不等于应用性能异常。
3. Code Cache 使用率高不必然表示缓存耗尽。
4. 类加载数量增长不必然表示类加载器泄漏。
5. Safepoint 不等于 GC 暂停。
6. VM Operation 不一定导致全局停顿。
7. JVM 内部线程 CPU 消耗必须结合事件语义分析。
8. 内部事件与应用性能异常之间必须保留证据和关联置信度。

最终形成对 JVM 内部运行机制的可观测、可分析和可诊断能力。

---

## 23. 下一份规范

**JPA-01-010《运行时诊断业务规范》**

下一份规范将定义 PFM-10 运行时诊断能力，重点覆盖：

- 在线 JVM 诊断。
- 远程 JVM 诊断。
- 运行时数据采集任务。
- 诊断会话与任务生命周期。
- 诊断动作分类和风险等级。
- 动态追踪与运行时探针。
- 线程、锁、内存和方法诊断。
- 诊断任务编排。
- 生产环境安全控制。
- 诊断结果和操作审计。

该规范将把前述性能分析能力转化为受控、可执行、可审计的运行时诊断业务流程。