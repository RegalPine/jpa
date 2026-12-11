# JPA-04-002 CPU Profile 分析规范

| 文档属性 | 内容 |
|---|---|
| 文档编号 | JPA-04-002 |
| 文档名称 | CPU Profile 分析规范 |
| 所属系列 | Java Performance Intelligence Architecture（JPA） |
| 所属架构域 | JPA-04 分析引擎 |
| 版本 | V1.0 |
| 状态 | 初稿 |
| 核心实现语言 | Rust |
| 上游规范 | JPA-01-003《CPU 性能分析业务规范》、JPA-02-003《CPU 与 Profile 本体规范》、JPA-02-007《类与方法本体规范》、JPA-04-001《统一事件处理引擎规范》 |
| 下游规范 | JPA-04-003《火焰图分析规范》、JPA-04-008《方法调用分析规范》、JPA-04-011《性能异常检测规范》、JPA-04-012《根因分析引擎规范》 |

---

## 1. 概述

### 1.1 建设背景

CPU Profile 是 Java 性能分析平台最核心的分析能力之一。

通过对 JVM 执行过程进行采样，可以观察：

- CPU 时间主要消耗在哪些方法。
- 哪些调用路径占用了较多 CPU。
- 哪些线程承担了主要计算工作。
- 哪些方法可能存在计算热点。
- 哪些代码路径存在异常 CPU 消耗。
- JIT 编译、内联和反优化对执行栈的影响。
- 不同时间段 CPU 消耗结构如何变化。

但是，CPU Profile 并不等于完整的方法执行记录。

常见 Profile 数据由采样器在特定时间间隔内收集，反映的是统计观测结果，而不是每次方法调用的完整历史。

因此，CPU Profile 分析必须严格区分：

- 采样次数。
- 采样权重。
- 估计 CPU 时间。
- 实际 CPU 时间。
- 方法调用次数。
- 方法执行次数。
- 方法自身消耗。
- 方法及其子调用的累计消耗。

### 1.2 建设目标

建立统一的 CPU Profile 分析能力：

1. 统一管理 Profile 会话。
2. 统一处理不同采集器的 Profile 数据。
3. 支持 CPU Profile。
4. 支持 Wall-clock Profile。
5. 支持 Allocation Profile。
6. 支持 Lock / Off-CPU Profile（以采集器实际能力为准）。
7. 支持调用栈解析。
8. 支持方法身份解析。
9. 支持线程维度分析。
10. 支持方法热点分析。
11. 支持调用路径分析。
12. 支持 Self / Total 指标。
13. 支持采样权重归一化。
14. 支持 Profile 差分。
15. 支持异常热点识别。
16. 支持采样质量评估。
17. 支持 JIT 内联帧处理。
18. 支持平台线程和虚拟线程分析。
19. 支持跨采集器 Profile 比较。
20. 为火焰图、方法分析和根因分析提供标准化数据。

### 1.3 设计定位

CPU Profile 分析引擎负责将原始 Profile 样本转换为可分析的调用栈统计结构。

核心流程：

```text
Profile Artifact
    -> Profile Parser
    -> Sample Normalization
    -> Stack Resolution
    -> Method Resolution
    -> Weight Normalization
    -> Stack Aggregation
    -> Method Aggregation
    -> Hotspot Analysis
    -> Profile Result
```

### 1.4 核心原则

| 原则 | 说明 |
|---|---|
| 采样语义优先 | 不把采样结果伪装成精确执行记录 |
| 权重明确 | 每种 Profile 都必须明确权重含义 |
| 时间类型分离 | CPU 时间与 Wall-clock 时间不可混用 |
| 栈身份稳定 | 不能只使用方法名称作为身份 |
| 来源可追溯 | 每个样本保留采集器及原始记录来源 |
| 质量透明 | 丢样、截断和符号缺失必须可见 |
| 统计谨慎 | 不将样本比例直接解释为精确资源消耗 |
| 结果可复现 | 记录解析器、聚合器和符号解析版本 |

---

## 2. Profile 领域模型

### 2.1 核心实体

```text
ProfileDomain
├── ProfileSession
├── ProfileRecording
├── ProfileSample
├── SampleWeight
├── SampleType
├── SamplingConfiguration
├── StackTrace
├── StackFrame
├── FrameSymbol
├── MethodReference
├── ThreadReference
├── ProfileAggregation
├── ProfileHotspot
├── ProfileComparison
└── ProfileQuality
```

### 2.2 ProfileSession

ProfileSession 表示一次逻辑性能采样活动。

```text
ProfileSession
├── SessionId
├── JVMInstanceId
├── ProfileType
├── Collector
├── CollectorVersion
├── StartTime
├── EndTime
├── SamplingConfiguration
├── TargetThreads
├── CollectionMode
├── ResourceBudget
├── SessionState
└── QualitySummary
```

一个 Session 可以产生多个 Recording。

例如：

- 连续采集。
- 分阶段采集。
- 分段保存。
- 多次导出。
- 失败后恢复采集。

### 2.3 ProfileRecording

ProfileRecording 表示一次实际生成的 Profile 数据记录。

```text
ProfileRecording
├── RecordingId
├── SessionId
├── ArtifactId
├── Format
├── FormatVersion
├── Collector
├── CollectorVersion
├── StartTime
├── EndTime
├── SampleCount
├── DroppedSampleCount
├── SamplingConfiguration
├── DataQuality
└── Provenance
```

### 2.4 ProfileSample

ProfileSample 表示一次采样观测。

```text
ProfileSample
├── SampleId
├── RecordingId
├── SampleType
├── SampleTime
├── SampleWeight
├── ThreadIdentity
├── StackTrace
├── Attributes
├── SourceRecordReference
└── Quality
```

Sample 不等于方法调用记录。

### 2.5 SampleType

```text
SampleType
├── CPU
├── WALL_CLOCK
├── ALLOCATION
├── LOCK
├── OFF_CPU
├── NATIVE
└── CUSTOM
```

不同 SampleType 的权重语义必须独立定义。

### 2.6 SampleWeight

```text
SampleWeight
├── Value
├── Unit
├── WeightKind
├── EstimationMethod
├── Confidence
└── OriginalValue
```

WeightKind 示例：

- Sample Count。
- CPU Time Estimate。
- Wall-clock Time Estimate。
- Allocated Bytes。
- Allocation Count Estimate。
- Event Count。
- Collector Defined Weight。

不能把所有 Weight 都解释为时间。

### 2.7 Profile 关系

```mermaid
erDiagram
    JVM_INSTANCE ||--o{ PROFILE_SESSION : owns
    PROFILE_SESSION ||--o{ PROFILE_RECORDING : produces
    PROFILE_RECORDING ||--o{ PROFILE_SAMPLE : contains
    PROFILE_SAMPLE ||--|| STACK_TRACE : references
    STACK_TRACE ||--o{ STACK_FRAME : contains
    STACK_FRAME }o--o| METHOD : resolves_to
    PROFILE_SAMPLE }o--o| THREAD : observed_on
    PROFILE_RECORDING ||--|| PROFILE_QUALITY : has
```

---

## 3. Profile 类型与分析语义

### 3.1 CPU Profile

CPU Profile 用于观察线程执行期间的 CPU 消耗分布。

典型采集方式：

- 定时 CPU 栈采样。
- JFR Execution Sample。
- async-profiler CPU 模式。
- 基于操作系统性能事件的采样。

核心分析指标：

- CPU Sample Count。
- CPU Sample Weight。
- Estimated CPU Time。
- Method Self Weight。
- Method Total Weight。
- Thread CPU Distribution。
- Call Path CPU Distribution。

### 3.2 Wall-clock Profile

Wall-clock Profile 观察线程在真实时间维度上的执行栈。

它可能包含：

- CPU 执行。
- 锁等待。
- I/O 等待。
- 条件等待。
- 调度等待。
- 其他阻塞或停顿时间。

Wall-clock Profile 不能直接作为 CPU 消耗报告。

### 3.3 Allocation Profile

Allocation Profile 观察对象分配活动。

可能包含：

- 分配样本。
- 分配字节权重。
- 分配对象数量估计。
- 分配调用栈。

必须区分：

- 分配事件采样。
- 精确分配事件。
- 按字节加权的估计结果。
- 对象数量估计。

不能假定所有分配采集器均能提供精确的对象分配总量。

### 3.4 Lock Profile

Lock Profile 用于分析锁竞争相关活动。

可能包括：

- 锁等待样本。
- 锁等待时长。
- 锁持有时间。
- 锁竞争事件。

具体语义依赖采集器。

### 3.5 Off-CPU Profile

Off-CPU Profile 用于分析线程未运行在 CPU 上的时间。

应区分：

- Blocked。
- Sleeping。
- Waiting。
- Runnable but not scheduled。
- I/O Wait。
- Kernel Wait。

Off-CPU 不能简单等同于 Java Thread.State。

### 3.6 类型隔离

不同 Profile 类型应具有独立的：

- Weight Unit。
- Aggregation Policy。
- Normalization Policy。
- Comparison Policy。
- Visualization Semantics。

不允许直接将 CPU Sample Weight 与 Allocation Weight 混合聚合。

---

## 4. 采样配置与质量

### 4.1 SamplingConfiguration

```text
SamplingConfiguration
├── SampleType
├── SamplingMode
├── SamplingInterval
├── SamplingFrequency
├── SamplingPeriod
├── StackDepthLimit
├── ThreadFilter
├── ClassFilter
├── MethodFilter
├── NativeFrameEnabled
├── KernelFrameEnabled
├── VirtualThreadEnabled
└── CollectorSpecificOptions
```

采样配置必须记录实际生效值，而不是只记录用户提交的期望值。

### 4.2 采样周期

采样周期影响：

- 样本数量。
- 采集开销。
- 热点识别能力。
- 短时方法的可观测概率。
- 统计方差。

较短采样周期通常能够获得更多样本，但也可能增加采集开销。

不能简单认为采样周期越短，分析结果就一定越准确。

### 4.3 采样频率

对于频率采样，理论采样次数可根据采样频率和持续时间估算。

但实际样本数可能受到：

- 线程活动状态。
- 采集器实现。
- 采样丢失。
- 调度机制。
- 采样中断延迟。

等因素影响。

### 4.4 ProfileQuality

```text
ProfileQuality
├── TotalSamples
├── AcceptedSamples
├── DroppedSamples
├── InvalidSamples
├── TruncatedStacks
├── UnknownFrames
├── UnresolvedMethods
├── MissingThreads
├── TimeCoverage
├── SamplingCoverage
├── QualityWarnings
└── QualityStatus
```

### 4.5 样本丢失

采集器应尽可能提供样本丢失信息。

如果无法获取准确丢失数量，应明确标记为 Unknown。

不能把未记录的样本数量默认视为零。

### 4.6 统计误差

Profile 结果是统计估计。

分析结果应保留：

- 样本数量。
- 权重总量。
- 采样周期。
- 采集持续时间。
- 丢样情况。
- 置信区间或估计误差（在具备可靠统计模型时）。

样本不足时，应降低热点结论的置信度。

---

## 5. 调用栈模型

### 5.1 StackTrace

```text
StackTrace
├── StackId
├── Frames
├── FrameCount
├── Truncated
├── CaptureSource
└── Quality
```

### 5.2 StackFrame

```text
StackFrame
├── FrameId
├── FrameType
├── MethodIdentity
├── ClassIdentity
├── NativeSymbol
├── SourceLocation
├── BytecodeOffset
├── InstructionPointer
├── InlineDepth
├── CompilationMetadata
└── ResolutionStatus
```

### 5.3 FrameType

```text
FrameType
├── JavaFrame
├── NativeFrame
├── JVMInternalFrame
├── KernelFrame
├── RuntimeFrame
└── UnknownFrame
```

### 5.4 方法身份

JavaFrame 必须尽可能关联 JPA-02-007 中定义的 Method Identity。

建议包含：

- ClassLoader Identity。
- Class Identity。
- Method Name。
- JVM Descriptor。
- Class Definition Version。
- Source Location。
- Bytecode Offset。

仅凭方法名称不能可靠识别方法。

### 5.5 Inline Frame

JIT 内联可能导致：

- 一个物理机器栈帧对应多个逻辑 Java 方法。
- 方法在机器栈中不再拥有独立物理帧。
- 栈展开依赖运行时元数据。

因此必须区分：

- Physical Frame。
- Logical Frame。
- Inline Frame。

聚合时应明确选择：

- 物理调用栈视图。
- 逻辑 Java 调用栈视图。

默认面向 Java 开发者展示逻辑调用栈，但必须保留物理帧映射关系。

### 5.6 栈截断

当栈深度受限时，应标记：

- Truncated = true。
- 最大捕获深度。
- 已捕获帧数。
- 截断来源。

截断栈不能被解释为完整调用路径。

---

## 6. 样本标准化

### 6.1 标准化流程

```mermaid
flowchart TD
    A[Raw Profile Data] --> B[Parse Recording]
    B --> C[Extract Samples]
    C --> D[Normalize Sample Type]
    D --> E[Normalize Weight]
    E --> F[Normalize Timestamp]
    F --> G[Resolve Thread]
    G --> H[Resolve Stack]
    H --> I[Resolve Method]
    I --> J[Validate Quality]
    J --> K[Normalized Profile Dataset]
```

### 6.2 采样权重转换

不同采集器可能使用不同的权重定义。

标准化必须记录：

- 原始权重。
- 原始单位。
- 标准权重。
- 标准单位。
- 转换算法。
- 转换依据。

### 6.3 时间估计

当采样器以固定周期采样时，可以在满足假设的条件下将样本权重转换为估计时间。

但需要考虑：

- 实际采样间隔。
- 采样丢失。
- 线程活动状态。
- 采样器统计语义。
- 采样周期变化。

估计时间不能冒充操作系统精确 CPU 时间。

### 6.4 时间归一化

不同样本的时间戳应统一到 JPA-02-011 规定的时间模型。

需要保留：

- 原始时间。
- 时间域。
- 转换结果。
- 时间精度。
- 时间不确定性。

---

## 7. 调用栈聚合

### 7.1 聚合目标

将大量 Profile Sample 转换为：

- 方法级统计。
- 调用栈级统计。
- 线程级统计。
- 调用路径统计。
- 类级统计。
- 包级统计。
- 运行时组件级统计。

### 7.2 Stack Aggregation

相同逻辑调用栈可以聚合为一个 Stack Aggregate。

聚合条件应考虑：

- Frame Identity。
- Frame Order。
- Inline Frame 语义。
- Native Frame Identity。
- Stack Truncation 状态。

### 7.3 Method Aggregation

Method Aggregate 记录：

```text
MethodAggregate
├── MethodIdentity
├── SampleCount
├── TotalWeight
├── SelfWeight
├── TotalEstimatedTime
├── SelfEstimatedTime
├── ThreadCount
├── StackCount
├── FirstObserved
├── LastObserved
└── Quality
```

### 7.4 Self Weight

Self Weight 表示该方法自身栈帧所关联的样本权重。

在典型的栈采样聚合中：

- 方法位于栈中。
- 样本权重计入该方法的 Total Weight。
- 当方法是对应逻辑栈的目标帧时，权重计入 Self Weight。

必须明确具体调用栈方向和聚合规则，防止父子关系反转。

### 7.5 Total Weight

Total Weight 表示该方法及其下游调用路径累计关联的样本权重。

通常：

```text
Total Weight >= Self Weight
```

但当不同聚合口径、过滤规则或栈展开策略不一致时，不应强制使用该关系校验所有结果。

### 7.6 栈方向

统一内部调用栈表示：

```text
Root -> ... -> Caller -> Callee
```

即从调用根部到叶子执行位置。

采集器原始栈方向可能不同，必须在解析时标准化。

### 7.7 聚合去重

相同 StackTrace 的样本可以聚合，但原始样本引用必须保留。

聚合不能丢失：

- 样本时间分布。
- 线程身份。
- 样本来源。
- 权重。
- 质量标记。

---

## 8. CPU 热点分析

### 8.1 热点定义

CPU Hotspot 是在指定 Profile 范围内具有较高 CPU 采样权重或估计 CPU 时间的方法、调用路径或组件。

热点不等于性能缺陷。

某个方法消耗较多 CPU 可能是正常业务负载的结果。

### 8.2 热点维度

支持：

- Method Hotspot。
- Class Hotspot。
- Package Hotspot。
- Stack Hotspot。
- Thread Hotspot。
- Component Hotspot。
- Native Hotspot。
- JVM Internal Hotspot。

### 8.3 核心指标

| 指标 | 说明 |
|---|---|
| Sample Count | 关联样本数量 |
| Self Sample Count | 自身样本数量 |
| Total Weight | 累计权重 |
| Self Weight | 自身权重 |
| Total CPU Time Estimate | 估计总 CPU 时间 |
| Self CPU Time Estimate | 估计自身 CPU 时间 |
| Weight Percentage | 权重占比 |
| Self Percentage | 自身权重占比 |
| Thread Count | 关联线程数 |
| Stack Count | 关联调用栈数量 |

### 8.4 占比计算

```text
Method Weight Percentage
=
Method Total Weight / Total Profile Weight * 100%
```

```text
Method Self Percentage
=
Method Self Weight / Total Profile Weight * 100%
```

不同 SampleType 不得共用同一个分母。

### 8.5 热点分类

```text
HotspotCategory
├── ApplicationCode
├── FrameworkCode
├── LibraryCode
├── JVMInternal
├── NativeRuntime
├── Kernel
└── Unknown
```

### 8.6 热点排序

支持：

- Total Weight Descending。
- Self Weight Descending。
- Estimated CPU Time Descending。
- Weight Percentage Descending。
- Self Percentage Descending。

### 8.7 热点识别策略

可以采用：

- Top N。
- 百分比阈值。
- 累计权重阈值。
- 相对基线增长。
- 时间段变化。
- 线程维度异常。

阈值应可配置，不应硬编码为单一规则。

### 8.8 热点误判

以下情况不能直接认定为性能问题：

- 正常业务计算量较大。
- 采样周期过短造成统计偏差。
- 线程数增加导致总 CPU 消耗增加。
- 某个方法是正常的框架入口。
- 某个方法被大量调用但自身计算成本较低。

热点分析需要结合负载、请求量和业务指标。

---

## 9. 线程维度分析

### 9.1 线程聚合

支持按以下维度统计：

- Platform Thread。
- Virtual Thread。
- Carrier Thread。
- JVM Internal Thread。
- Thread Pool Worker。

### 9.2 线程指标

```text
ThreadProfileAggregate
├── ThreadIdentity
├── ThreadType
├── SampleCount
├── CPUWeight
├── WallClockWeight
├── TopMethods
├── TopStacks
├── ActiveTimeRange
└── Quality
```

### 9.3 虚拟线程

必须区分：

- Virtual Thread。
- Carrier Thread。

虚拟线程执行时可能挂载到 Carrier Thread。

Carrier Thread 的 CPU 样本不能无条件全部归属到某个虚拟线程。

当采集器缺少虚拟线程上下文时，应明确标记：

- Thread Identity Unavailable。
- Carrier Attribution Only。
- Attribution Confidence。

### 9.4 线程池

支持按线程池 Worker 进行聚合，但必须有可靠的线程池身份映射。

不能仅根据线程名称推断线程池身份。

### 9.5 线程热点

识别：

- CPU 消耗最高线程。
- CPU 消耗增长最快线程。
- 单线程 CPU 饱和候选。
- 多线程竞争候选。
- JVM 内部线程异常消耗。

CPU Profile 本身不能证明线程之间存在锁竞争。

---

## 10. 调用路径分析

### 10.1 Call Path

Call Path 表示从调用根部到采样位置的逻辑方法序列。

### 10.2 调用路径指标

- Total Weight。
- Self Weight。
- Sample Count。
- Estimated CPU Time。
- Thread Count。
- Observation Count。

### 10.3 调用路径聚合

允许：

- 精确调用路径聚合。
- 前缀路径聚合。
- 指定方法的调用路径聚合。
- 指定类的调用路径聚合。
- 指定线程的调用路径聚合。

### 10.4 调用路径过滤

支持：

- 类过滤。
- 包过滤。
- 方法过滤。
- Native Frame 过滤。
- JVM Internal Frame 过滤。
- 线程过滤。
- 样本时间范围过滤。

### 10.5 过滤语义

必须明确过滤发生在：

- 样本读取阶段。
- 栈解析阶段。
- 栈聚合阶段。
- 结果展示阶段。

不同阶段的过滤会产生不同统计结果。

默认建议：先保留完整数据集，在分析视图中执行过滤；确需降低计算量时，再执行显式的分析级过滤。

---

## 11. Profile 时间分析

### 11.1 时间范围

Profile 时间范围包括：

- Recording Start Time。
- Recording End Time。
- Sample Time Range。
- Effective Sampling Range。

### 11.2 时间切片

支持：

- 固定时间窗口。
- 用户选择时间段。
- 异常前后时间段。
- Trace 时间段。
- GC 周期时间段。

### 11.3 时间序列热点

支持按时间窗口计算：

- CPU Weight。
- Self Weight。
- Method Percentage。
- Top N Methods。
- Thread Distribution。

### 11.4 热点变化

识别：

- 新增热点。
- 持续热点。
- 突发热点。
- 消失热点。
- 权重显著变化热点。

### 11.5 时间精度限制

当 Profile 采样间隔大于用户选择的时间窗口时，应提示数据不足。

不能将稀疏样本插值为精确执行时间序列。

---

## 12. Profile 差分分析

### 12.1 差分目标

比较两个 Profile，识别 CPU 消耗结构的变化。

典型场景：

- 版本升级前后。
- 参数调整前后。
- 代码修改前后。
- 负载变化前后。
- JVM 参数调整前后。

### 12.2 Comparison Model

```text
ProfileComparison
├── ComparisonId
├── BaselineRecording
├── CandidateRecording
├── ComparisonType
├── NormalizationPolicy
├── CompatibilityCheck
├── DifferenceResult
├── QualityAssessment
└── ComparisonConclusion
```

### 12.3 比较前置条件

需要比较：

- Profile 类型。
- JVM 版本。
- 采集器类型。
- 采集器版本。
- 采样频率。
- 采样时长。
- 线程范围。
- 业务负载。
- CPU 资源配置。
- 环境配置。

### 12.4 归一化

当两个 Profile 的采集时长或采样频率不同，不能直接比较原始样本数。

可以比较：

- 每单位时间权重。
- 权重百分比。
- 每请求权重（有可靠请求数量时）。
- 每事务权重（有可靠事务数量时）。

### 12.5 差分指标

```text
Weight Delta
=
Candidate Weight - Baseline Weight
```

```text
Weight Change Percentage
=
(Candidate Weight - Baseline Weight)
/
Baseline Weight * 100%
```

当 Baseline Weight 为零或过小时，必须使用单独的新增热点规则，不能计算不稳定的百分比。

### 12.6 方法身份匹配

方法匹配应基于稳定方法身份。

对于：

- ClassLoader 变化。
- 类定义变化。
- 方法签名变化。
- 类重定义。

应明确匹配规则。

不能只根据方法名称匹配。

### 12.7 差分结论

差分结果至少分为：

- Regression Candidate。
- Improvement Candidate。
- Stable。
- Inconclusive。

性能回归候选不等于已经证明代码存在性能缺陷。

---

## 13. JIT 与运行时栈分析

### 13.1 JIT 相关信息

支持关联：

- Compilation Event。
- Compiled Method。
- Compilation Level。
- Inlining Information。
- Deoptimization。
- OSR。
- Code Cache 信息。

### 13.2 JIT 内联影响

JIT 内联会改变物理机器栈和逻辑 Java 调用栈之间的关系。

分析引擎必须允许：

- 展示逻辑 Java 方法栈。
- 展示物理机器栈。
- 展示内联关系。
- 展示无法还原的栈帧。

### 13.3 编译代码映射

当采集器可以提供代码地址和编译元数据时，应建立：

```text
InstructionPointer
    -> CompiledMethod
    -> LogicalInlineFrames
    -> JavaMethod
```

### 13.4 符号缺失

当无法解析 Native 或 JVM 内部符号时：

- 保留地址。
- 保留模块信息。
- 标记 Unresolved。
- 不删除原始帧。

### 13.5 反优化分析

可以关联 Deoptimization 事件和 Profile 变化。

但时间相邻不意味着反优化必然导致 CPU 热点变化，需要额外证据。

---

## 14. 跨来源 Profile 统一

### 14.1 支持来源

- JFR。
- async-profiler。
- perf。
- JVMTI 相关采样。
- 其他符合统一模型的 Profile 数据。

### 14.2 来源能力声明

每种采集器必须声明：

- Profile 类型。
- 采样机制。
- 权重定义。
- 时间语义。
- 栈展开能力。
- Native 支持。
- Kernel 支持。
- 虚拟线程支持。
- 丢样统计能力。
- JIT 内联解析能力。

### 14.3 统一策略

统一模型不意味着所有采集器的数据完全等价。

不同采集器可能存在：

- 采样机制差异。
- 时间精度差异。
- 栈展开差异。
- 线程上下文差异。
- 统计权重差异。

必须保留 Source Semantics。

### 14.4 跨来源比较

只有在样本类型、权重语义和统计口径兼容时，才允许直接比较。

否则应：

- 显示差异。
- 选择可比指标。
- 进行受约束的归一化。
- 降低结论置信度。

---

## 15. 分析结果模型

### 15.1 ProfileAnalysisResult

```text
ProfileAnalysisResult
├── ResultId
├── RecordingId
├── AnalysisVersion
├── AnalysisScope
├── ProfileType
├── TotalWeight
├── TotalSamples
├── MethodAggregates
├── StackAggregates
├── ThreadAggregates
├── Hotspots
├── QualitySummary
├── Warnings
└── Provenance
```

### 15.2 Hotspot Result

```text
ProfileHotspot
├── HotspotId
├── TargetIdentity
├── HotspotType
├── TotalWeight
├── SelfWeight
├── WeightPercentage
├── Rank
├── SampleCount
├── TimeRange
├── RelatedStacks
├── Confidence
└── Evidence
```

### 15.3 证据追溯

每个热点必须能追溯到：

- Profile Recording。
- 原始 Sample。
- Stack Trace。
- Method Identity。
- 采集器。
- 采样配置。
- 聚合规则版本。

### 15.4 结果置信度

置信度需要考虑：

- 样本量。
- 采样质量。
- 栈完整度。
- 方法解析质量。
- 采样器权重可靠性。
- Profile 覆盖范围。

不能简单将样本数作为唯一置信度指标。

---

## 16. 性能与资源管理

### 16.1 计算任务

CPU Profile 分析主要包含：

- 样本解析。
- 栈符号解析。
- 方法身份解析。
- 栈聚合。
- 方法聚合。
- 热点排序。
- Profile 差分。

### 16.2 优化策略

采用：

- Stack Interning。
- Method Identity Cache。
- Hash-based Aggregation。
- 分块读取。
- 并行聚合。
- 列式存储。
- 增量计算。
- 结果缓存。

### 16.3 Stack Interning

对相同调用栈进行共享存储，避免重复保存完整帧序列。

### 16.4 增量处理

对于持续生成的 Profile，可以增量更新：

- 样本总数。
- 权重总量。
- 方法聚合。
- 栈聚合。
- 时间窗口统计。

增量结果必须记录处理偏移和检查点。

### 16.5 内存控制

大规模 Profile 不应一次性全部加载到内存。

应支持：

- 分块处理。
- 磁盘中间结果。
- 按需加载调用栈。
- 分页读取聚合结果。

---

## 17. Rust 技术实现建议

### 17.1 模块结构

```text
profile_engine/
├── domain/
│   ├── session/
│   ├── recording/
│   ├── sample/
│   ├── weight/
│   ├── stack/
│   ├── frame/
│   ├── method/
│   ├── thread/
│   └── quality/
├── ingestion/
├── parser/
├── normalization/
├── symbolization/
├── stack_resolver/
├── method_resolver/
├── weight_engine/
├── stack_aggregation/
├── method_aggregation/
├── thread_aggregation/
├── hotspot/
├── timeline/
├── comparison/
├── jit/
├── quality/
├── repository/
└── application/
```

### 17.2 核心类型

```rust
pub struct ProfileSample {
    pub sample_id: SampleId,
    pub recording_id: RecordingId,
    pub sample_type: SampleType,
    pub timestamp: EventTimestamp,
    pub weight: SampleWeight,
    pub thread: Option<ThreadIdentity>,
    pub stack: StackReference,
    pub quality: SampleQuality,
}
```

```rust
pub struct SampleWeight {
    pub value: f64,
    pub unit: WeightUnit,
    pub kind: WeightKind,
    pub source_value: Option<f64>,
    pub source_unit: Option<String>,
}
```

具体实现应避免使用无约束浮点值表示所有计量单位；涉及精确计量时应使用明确的整数或定点表示。

### 17.3 聚合接口

```rust
pub trait ProfileAggregator: Send + Sync {
    fn aggregation_type(&self) -> AggregationType;

    async fn aggregate(
        &self,
        context: &AggregationContext,
        input: ProfileDatasetRef,
    ) -> Result<ProfileAggregationResult, ProfileError>;
}
```

### 17.4 计算与展示分离

Profile Engine 只提供结构化分析结果。

火焰图、树形视图、时间线和图形渲染由 JPA-04-003 及应用层负责。

---

## 18. 测试与验证

### 18.1 样本语义测试

验证：

- CPU Sample。
- Wall-clock Sample。
- Allocation Sample。
- Lock Sample。
- Off-CPU Sample。

确保权重和统计口径不会混淆。

### 18.2 调用栈测试

验证：

- Java Frame。
- Native Frame。
- JVM Internal Frame。
- Kernel Frame。
- Unknown Frame。
- Inline Frame。
- Truncated Stack。

### 18.3 聚合测试

验证：

- Stack Aggregation。
- Method Aggregation。
- Self Weight。
- Total Weight。
- Thread Aggregation。
- Hotspot Ranking。

### 18.4 统计测试

验证：

- 固定采样频率。
- 不规则采样间隔。
- 丢样。
- 样本数量不足。
- 权重归一化。
- 时间估计。
- Profile 差分。

### 18.5 JVM 兼容测试

覆盖：

- Java 8。
- Java 11。
- Java 17。
- Java 21。
- Java 25。

需要验证不同 JVM 版本和采集器对：

- 栈展开。
- JIT 内联。
- Native Frame。
- 虚拟线程。
- Profile 导出。

的支持情况。

### 18.6 验收标准

| 编号 | 验收项 | 标准 |
|---|---|---|
| CPU-001 | Profile Session | 支持会话管理 |
| CPU-002 | Profile Recording | 支持记录管理 |
| CPU-003 | Sample Model | 支持统一样本模型 |
| CPU-004 | Sample Type | 正确区分各类 Profile |
| CPU-005 | Weight | 正确处理权重和单位 |
| CPU-006 | Stack Resolution | 支持多类型栈帧 |
| CPU-007 | Method Identity | 使用稳定方法身份 |
| CPU-008 | Inline Frame | 支持逻辑内联帧 |
| CPU-009 | Method Aggregation | 支持方法聚合 |
| CPU-010 | Stack Aggregation | 支持调用栈聚合 |
| CPU-011 | Self/Total | 正确区分自身和累计权重 |
| CPU-012 | Hotspot | 支持多维热点识别 |
| CPU-013 | Thread Analysis | 支持线程维度统计 |
| CPU-014 | Virtual Thread | 正确区分虚拟线程和载体线程 |
| CPU-015 | Timeline | 支持时间切片分析 |
| CPU-016 | Comparison | 支持 Profile 差分 |
| CPU-017 | Quality | 支持质量和误差评估 |
| CPU-018 | Provenance | 支持原始样本追溯 |
| CPU-019 | Cross Collector | 支持多采集器统一接入 |
| CPU-020 | Large Profile | 支持大规模 Profile 分析 |
| CPU-021 | Incremental | 支持增量处理 |
| CPU-022 | Resource Control | 支持资源预算 |

---

## 19. 架构决策记录

| 决策编号 | 决策 | 说明 |
|---|---|---|
| ADR-CPU-001 | Profile 作为独立领域对象 | 不简化为普通事件 |
| ADR-CPU-002 | Sample 与 Invocation 分离 | 采样不等于调用记录 |
| ADR-CPU-003 | Weight 类型化 | 不混用样本数、时间和字节 |
| ADR-CPU-004 | CPU 与 Wall-clock 分离 | 避免指标语义错误 |
| ADR-CPU-005 | 逻辑栈与物理栈分离 | 正确处理 JIT 内联 |
| ADR-CPU-006 | 方法身份使用稳定标识 | 避免同名方法冲突 |
| ADR-CPU-007 | Profile 结果携带质量信息 | 防止过度解释 |
| ADR-CPU-008 | 差分前进行兼容性检查 | 避免错误比较 |
| ADR-CPU-009 | 采集器语义必须保留 | 不强制不同来源完全等价 |
| ADR-CPU-010 | Profile 计算与可视化分离 | 便于多端复用 |

---

## 20. 最终设计结论

CPU Profile 分析引擎应建立在统一样本模型、调用栈模型、方法身份模型和权重模型之上。

其核心能力包括：

1. 多来源 Profile 数据统一处理。
2. CPU、Wall-clock、Allocation 等 Profile 类型隔离。
3. 采样权重标准化。
4. 调用栈符号解析。
5. JIT 内联帧还原。
6. 方法级、调用栈级和线程级聚合。
7. Self / Total 指标计算。
8. CPU 热点识别。
9. 时间切片分析。
10. Profile 差分。
11. 采样质量与统计误差评估。
12. 原始样本和分析证据追溯。

核心设计原则：

**Profile 是统计观测，不是精确执行记录；采样权重是具有来源语义的度量，不是通用数值；热点是待解释的性能现象，不是自动成立的根因。**

后续火焰图、方法调用分析和性能根因分析均应复用本规范定义的 Profile 数据模型与聚合结果。