# JPA-03-006 CPU Profiler 集成规范

- **规范编号**：JPA-03-006
- **规范名称**：CPU Profiler 集成规范
- **英文名称**：CPU Profiler Integration Specification
- **版本**：V1.0
- **状态**：初稿
- **所属系列**：JPA-03 采集与集成架构
- **适用产品**：Java Performance Intelligence Platform
- **核心技术**：Rust + async-profiler + JFR + OS Profiler
- **关联规范**：
  - JPA-01-003《CPU 性能分析业务规范》
  - JPA-02-003《CPU 与 Profile 本体规范》
  - JPA-02-006《线程与锁本体规范》
  - JPA-02-007《类与方法本体规范》
  - JPA-02-011《时间与关联语义规范》
  - JPA-02-012《统一性能数据模型规范》
  - JPA-03-001《JVM 数据采集总体规范》
  - JPA-03-003《JFR 采集规范》
  - JPA-03-004《Attach 与动态诊断规范》
  - JPA-03-005《JVMTI Agent 规范》
  - JPA-03-010《运行时探针与字节码增强规范》
  - JPA-04-002《CPU Profile 分析规范》
  - JPA-04-003《火焰图分析规范》
  - JPA-05-007《生产环境安全控制规范》

---

## 1. 概述

### 1.1 建设目的

建立统一的 CPU Profiler 集成体系，使平台能够利用不同操作系统、不同 JVM 和不同采集器获取 CPU 及线程执行相关的 Profile 数据。

平台不重新实现所有底层 Profiling 技术，而是建立统一的 Profiler Adapter、Profile Session、Raw Profile、Stack Trace 和采样数据模型。

核心目标：

1. 支持成熟 Profiler 的集成。
2. 支持 CPU Sampling。
3. 支持 Wall-clock Sampling。
4. 支持 Off-CPU / Lock 相关采集能力。
5. 支持 JVM、Native 和 Kernel 调用栈。
6. 支持多种采集器数据格式。
7. 支持统一 Profile 数据模型。
8. 支持 Profile 文件离线导入。
9. 支持在线和离线分析的一致性。
10. 控制 Profiling 对目标 JVM 的性能影响。

### 1.2 设计定位

CPU Profiler 是性能采集层组件。

其主要职责是：

- 采集执行样本。
- 记录调用栈。
- 记录样本时间。
- 记录样本权重。
- 记录线程和执行上下文。
- 保存原始 Profile。
- 提供采集元数据。
- 将数据交付统一分析引擎。

CPU Profiler 不负责：

- 最终热点方法排名。
- 完整调用关系推断。
- 根因分析。
- 业务调用链还原。
- 性能优化建议。
- Profile 差分结论。

上述职责属于 JPA-04 分析引擎。

### 1.3 关键技术原则

| 原则 | 说明 |
|---|---|
| 优先复用成熟工具 | 不重复实现内核级采样器 |
| 多后端统一 | 不绑定单一 Profiler |
| 原始数据保留 | 保留原始 Profile 文件和元数据 |
| 语义不混淆 | CPU Time、Wall-clock Time、Off-CPU 分离 |
| 权重可追溯 | 样本权重必须保留来源和单位 |
| 栈帧可解析 | JVM、Native、Kernel 帧统一建模 |
| 开销可控 | 采样频率、持续时间和资源预算可控 |
| 数据质量可见 | 丢样、截断和符号缺失不能隐藏 |

---

## 2. Profiler 技术选型

### 2.1 候选采集器

平台 V1.0 重点支持以下采集器。

| 工具 | 技术定位 | 优先级 |
|---|---|---|
| async-profiler | JVM Native Sampling Profiler | P0 |
| JFR | JVM 原生事件与执行观测 | P0 |
| Linux perf | Linux 系统级性能采样 | P1 |
| macOS Instruments / 系统采样 | macOS 系统级分析 | P2 |
| Windows ETW | Windows 系统级性能采集 | P2 |
| JVMTI 自研采样 | 特定底层观测能力 | P3 |

### 2.2 async-profiler

<text weight="medium">核心集成采集器。</text>

<text color="secondary" size="sm">项目：async-profiler</text>

async-profiler 是面向 JVM 的低开销采样 Profiler，支持多种事件和调用栈类型。

平台重点利用：

- CPU Profiling。
- Wall-clock Profiling。
- Allocation Profiling。
- Lock Profiling。
- Native Stack。
- Kernel Stack（取决于平台和权限）。
- JFR 格式输出。
- Flame Graph 相关输出。

集成原则：

1. 将 async-profiler 作为外部采集器管理。
2. 优先通过其受支持的启动和控制方式运行。
3. 不在 V1.0 中重写其底层采样机制。
4. 保留工具版本及参数。
5. 通过统一 Adapter 规范屏蔽工具差异。
6. 对不同事件模式分别定义数据语义。
7. 将原始输出保存为可复现分析的 Artifact。

### 2.3 JFR

JFR 作为 JVM 原生事件采集来源。

适用于：

- Execution Sample。
- Thread Park。
- Java Monitor Enter。
- Native Method Sample（取决于事件能力）。
- JVM 内部事件。
- GC 事件。
- 类加载和编译事件。

JFR 中的 Execution Sample 与 async-profiler CPU Sample 不应直接视为完全相同的采样机制。

必须保留：

- Event Type。
- Sampling Period。
- Event Timestamp。
- Thread Identity。
- Stack Trace。
- JDK Version。
- Recording Configuration。

### 2.4 Linux perf

Linux perf 用于更深入的系统级分析。

可以提供：

- CPU 周期。
- 指令数。
- Cache Miss。
- Context Switch。
- CPU Clock。
- Task Clock。
- Kernel Stack。
- Native Stack。

使用时需要考虑：

- Linux Kernel 版本。
- perf_event 权限。
- 容器权限。
- perf_event_paranoid。
- PMU 可用性。
- CPU 架构。
- 内核符号和调试符号。

perf 数据不应未经校验就直接与 JVM Profile 合并。

### 2.5 采集器策略

V1.0 推荐：

- JVM CPU Profiling：async-profiler。
- JVM 原生事件：JFR。
- Linux 系统级性能：perf。
- 线程状态和标准指标：JMX。
- 特殊底层事件：JVMTI Agent。

不建议开发独立的全功能 Native CPU Profiler 作为 V1.0 的前置条件。

---

## 3. Profiling 类型与语义

### 3.1 Profile 类型

平台统一定义：

| Profile Type | 语义 | 主要用途 |
|---|---|---|
| CPU Sampling | 线程执行期间的 CPU 样本 | CPU 热点 |
| Wall-clock Sampling | 时间窗口内的线程栈样本 | 响应延迟与等待分析 |
| Off-CPU Profiling | 线程不在 CPU 上执行时的观测 | 阻塞与调度分析 |
| Allocation Profiling | 对象分配行为采样 | 分配热点 |
| Lock Profiling | 锁竞争相关观测 | 锁等待 |
| Hardware Counter Profiling | 硬件性能计数器 | 微架构性能分析 |

这些类型不应使用相同的统计解释。

### 3.2 CPU Sampling

CPU Sampling 关注线程实际获得 CPU 执行资源时的样本。

主要用于：

- 识别 CPU 热点。
- 识别高 CPU 消耗方法。
- 分析计算密集型代码。
- 识别忙循环。
- 分析线程 CPU 使用分布。

CPU Sampling 结果通常是统计估计，不是完整方法执行记录。

### 3.3 Wall-clock Sampling

Wall-clock Sampling 按时间间隔观测线程调用栈。

可以观察：

- 正在执行的线程。
- 等待中的线程。
- 阻塞中的线程。
- 睡眠线程。
- I/O 等待线程。
- 锁等待线程。

不同采集器对线程状态的采集能力不同。

不能把 Wall-clock Sample 数量直接解释为 CPU 消耗。

### 3.4 Off-CPU Profiling

Off-CPU Profiling 关注线程未获得 CPU 执行的时间区间及相关等待原因。

可用于识别：

- 锁等待。
- I/O 等待。
- 调度延迟。
- 系统调用等待。
- 线程休眠。
- 线程阻塞。

Off-CPU 数据通常需要操作系统调度或相关事件支持。

Wall-clock Sampling 与 Off-CPU Profiling 不等价：

- Wall-clock Sampling 是周期性观察线程栈。
- Off-CPU Profiling 通常基于线程离开和重新获得 CPU 的事件记录等待区间。

### 3.5 Allocation Profiling

Allocation Profiling 关注对象分配行为。

主要用于：

- 分配热点方法。
- 高频短生命周期对象。
- 大对象分配。
- 分配速率估计。
- GC 压力来源分析。

采样结果可能是估算分配量，不能将采样对象数量直接解释为精确分配对象数量。

### 3.6 Lock Profiling

Lock Profiling 关注锁竞争及等待行为。

必须区分：

- Monitor Contention。
- Explicit Lock Contention。
- Lock Acquisition。
- Lock Hold Time。
- Thread Parking。
- Off-CPU Waiting。

具体可观测能力取决于采集器实现。

---

## 4. 统一 Profiler 架构

### 4.1 总体结构

```mermaid
flowchart TB
    A[Diagnostic Task]
    B[Profiler Manager]
    C[Profiler Registry]
    D[Profiler Adapter]
    E[async-profiler]
    F[JFR]
    G[Linux perf]
    H[Other Profiler]
    I[Raw Profile Artifact]
    J[Profile Parser]
    K[Unified Profile Model]
    L[Analysis Engine]

    A --> B
    B --> C
    C --> D
    D --> E
    D --> F
    D --> G
    D --> H
    E --> I
    F --> I
    G --> I
    H --> I
    I --> J
    J --> K
    K --> L
```

### 4.2 分层设计

| 层级 | 职责 |
|---|---|
| Profiler Manager | 统一管理 Profiling 会话 |
| Profiler Registry | 采集器注册和能力发现 |
| Profiler Adapter | 屏蔽不同工具差异 |
| Profiler Runtime | 启停和状态管理 |
| Raw Artifact Store | 保存原始 Profile |
| Profile Parser | 解析原始文件 |
| Profile Normalizer | 标准化数据 |
| Profile Quality Analyzer | 评估数据质量 |

### 4.3 采集器注册

每个 Profiler Adapter 必须声明：

- Profiler ID。
- Profiler Name。
- Profiler Version。
- Supported OS。
- Supported Architecture。
- Supported JVM。
- Supported Profile Types。
- Supported Output Formats。
- Required Permissions。
- Capability Set。
- Resource Characteristics。

### 4.4 Adapter 接口

建议定义统一抽象：

```rust
pub trait ProfilerAdapter: Send + Sync {
    fn descriptor(&self) -> ProfilerDescriptor;

    async fn detect(
        &self,
        target: &JvmTarget,
    ) -> Result<ProfilerCapabilities>;

    async fn prepare(
        &self,
        request: &ProfileRequest,
    ) -> Result<PreparedProfile>;

    async fn start(
        &self,
        prepared: PreparedProfile,
    ) -> Result<ProfileSessionHandle>;

    async fn stop(
        &self,
        handle: ProfileSessionHandle,
    ) -> Result<ProfileArtifact>;

    async fn status(
        &self,
        handle: &ProfileSessionHandle,
    ) -> Result<ProfileSessionStatus>;
}
```

实际 Rust 接口应根据异步运行时和对象生命周期进行进一步细化。

### 4.5 采集器与分析器分离

Profiler Adapter 负责产生数据。

Profile Parser 负责解析数据。

Profile Analyzer 负责解释数据。

三者不得合并为一个不可替换的工具模块。

---

## 5. Profile Session 生命周期

### 5.1 生命周期

```mermaid
stateDiagram-v2
    [*] --> CREATED
    CREATED --> VALIDATING
    VALIDATING --> PREPARED
    VALIDATING --> REJECTED
    PREPARED --> STARTING
    STARTING --> RUNNING
    STARTING --> FAILED
    RUNNING --> STOPPING
    RUNNING --> DEGRADED
    DEGRADED --> STOPPING
    STOPPING --> COMPLETED
    STOPPING --> FAILED
    COMPLETED --> [*]
    REJECTED --> [*]
    FAILED --> [*]
```

### 5.2 Session 属性

每个 Profile Session 必须记录：

- Session ID。
- JVMInstance ID。
- Profiler ID。
- Profiler Version。
- Profile Type。
- Start Time。
- Stop Time。
- Duration。
- Sampling Configuration。
- Target Process Identity。
- Environment Snapshot。
- Resource Budget。
- Permission Context。
- Artifact References。
- Session Status。

### 5.3 会话状态

状态包括：

- CREATED。
- VALIDATING。
- PREPARED。
- STARTING。
- RUNNING。
- DEGRADED。
- STOPPING。
- COMPLETED。
- FAILED。
- CANCELLED。
- TIMEOUT。

### 5.4 会话隔离

同一 JVM 上并发 Profiling 必须经过冲突检查。

例如：

- 多个 CPU Profile。
- CPU Profile 与 Wall-clock Profile。
- 多个 Allocation Profile。
- JFR Recording 与 async-profiler。
- perf 与其他系统级采样。

并发采集可能产生额外开销，或共享底层资源。

平台必须显式声明兼容性，不得默认允许所有组合。

---

## 6. Profile 采样模型

### 6.1 基本模型

Profile Sample 是一次采样观测。

建议统一表示：

```text
ProfileSample
├── Sample ID
├── Profile Session ID
├── Timestamp
├── Duration
├── Thread Identity
├── Stack Trace
├── Sample Type
├── Sample Weight
├── Weight Unit
├── CPU Identity
├── Execution State
└── Quality Metadata
```

### 6.2 样本与方法调用

一个 Profile Sample 不等于一次方法调用。

同一个方法可能被多个样本观察到。

一个样本也可能包含多个方法栈帧。

因此：

- Sample Count 不等于 Invocation Count。
- Sample Weight 不等于精确执行时间。
- Stack Depth 不等于方法调用次数。
- 方法出现次数不等于实际调用次数。

### 6.3 Sample Weight

采样权重必须保留：

- 原始权重。
- 权重单位。
- 采集器定义。
- 估算方式。
- 是否经过归一化。
- 是否经过聚合。

不能将不同采集器的 Weight 不经转换就相加。

### 6.4 Sampling Interval

采样间隔必须明确记录：

- Requested Interval。
- Actual Interval。
- Sampling Period。
- Sampling Frequency。
- Sampling Mode。

采样间隔可能受到操作系统定时器、采样器实现和目标 JVM 负载影响。

### 6.5 Sampling Loss

必须监测：

- Dropped Samples。
- Lost Events。
- Stack Unavailable。
- Buffer Overflow。
- Parser Rejection。
- Truncated Stack。

如果采集器无法准确报告丢样数量，应记录为 UNKNOWN，而不是填入零。

---

## 7. CPU Profiling 集成

### 7.1 CPU Profile 目标

CPU Profile 用于估算程序在 CPU 上的执行分布。

核心输出：

- CPU Sample。
- Stack Trace。
- Thread Identity。
- Method Frame。
- Native Frame。
- Kernel Frame（支持时）。
- Sample Weight。

### 7.2 CPU 使用率与 CPU Profile

必须区分：

| 指标 | 语义 |
|---|---|
| Process CPU Usage | 进程在某时间区间的 CPU 使用率 |
| Process CPU Time | 进程累计 CPU 消耗 |
| Thread CPU Time | 线程累计 CPU 消耗 |
| CPU Sample | 采样时刻的执行栈 |
| CPU Profile Weight | 样本权重 |
| CPU Utilization | 相对可用 CPU 容量的使用比例 |

CPU Usage 与 CPU Profile 互相补充，但不是同一指标。

### 7.3 CPU Profile 采集流程

```text
Select JVM
    ↓
Detect Profiler
    ↓
Validate Permissions
    ↓
Configure CPU Event
    ↓
Apply Resource Budget
    ↓
Start Profile
    ↓
Collect Samples
    ↓
Stop Profile
    ↓
Persist Raw Artifact
    ↓
Parse and Normalize
```

### 7.4 CPU 样本聚合

采集层可以提供原始栈和权重。

以下聚合属于分析层：

- Self Weight。
- Total Weight。
- Self Time Estimate。
- Total Time Estimate。
- Method Hotspot。
- Package Hotspot。
- Thread Hotspot。

采集层不得提前将样本折叠成不可还原的热点摘要。

---

## 8. Wall-clock Profiling 集成

### 8.1 采集目标

Wall-clock Profiling 用于观察线程在时间维度上的栈分布。

它不要求线程正在消耗 CPU。

### 8.2 主要场景

- 请求响应时间长。
- 线程池工作线程长期等待。
- 锁竞争。
- 网络等待。
- 文件 I/O 等待。
- 线程睡眠。
- 线程调度延迟候选。

### 8.3 采样模型

```text
WallClockSample
├── Sample Timestamp
├── Thread Identity
├── Thread State
├── Stack Trace
├── Sampling Interval
└── Observation Quality
```

### 8.4 状态解释

线程状态必须保留原始采集器语义。

不能仅凭 Wall-clock Sample 推断：

- 精确阻塞起始时间。
- 精确阻塞结束时间。
- 精确锁等待时长。
- 请求实际执行时间。

### 8.5 与 CPU Profile 的联合分析

CPU Profile 和 Wall-clock Profile 可以联合分析：

| 观察结果 | 可能解释 |
|---|---|
| CPU 高，Wall-clock 高 | 计算密集或执行时间长 |
| CPU 低，Wall-clock 高 | 等待、阻塞或休眠 |
| CPU 高，线程数高 | 并发计算或过度并发 |
| CPU 低，线程池饱和 | 等待或资源瓶颈候选 |

以上仅是诊断线索，不构成因果结论。

---

## 9. Off-CPU Profiling 集成

### 9.1 技术来源

Off-CPU 数据可能来自：

- Linux perf。
- eBPF。
- 操作系统调度事件。
- 特定 Profiler。
- 线程状态事件。

V1.0 不要求自研完整 eBPF Profiler。

### 9.2 观测内容

- Thread Switch Out。
- Thread Switch In。
- Off-CPU Duration。
- Scheduling Delay。
- Blocked Stack。
- Wakeup Event。
- CPU Migration（支持时）。

### 9.3 关联模型

Off-CPU 区间必须具备：

- Thread Identity。
- Start Timestamp。
- End Timestamp。
- Duration。
- Stack Context。
- Event Source。
- Clock Source。
- Data Quality。

### 9.4 诊断限制

Off-CPU 时间不等于锁等待时间。

线程未运行可能由多种因素造成：

- I/O。
- 锁。
- 调度。
- 休眠。
- 条件变量。
- 资源等待。

必须结合系统事件和 JVM 事件进行进一步判断。

---

## 10. Allocation 与 Lock Profile 集成

### 10.1 Allocation Profile

Allocation Profile 的数据必须包括：

- Allocation Event / Sample。
- Allocated Class。
- Allocation Size。
- Allocation Weight。
- Allocation Stack。
- Thread Identity。
- Sampling Policy。

不同采集器对分配采样的权重定义可能不同。

### 10.2 Lock Profile

Lock Profile 必须尽可能保留：

- Lock Identity（可获得时）。
- Thread Identity。
- Contention Start。
- Contention End。
- Wait Duration。
- Acquisition Result。
- Lock Type。
- Event Source。

如果只有采样栈，没有精确等待区间，不得输出精确锁等待时间。

### 10.3 采集器差异

Allocation 和 Lock Profile 应由统一 Adapter 管理，但必须保留各采集器的原始语义。

不得假设 async-profiler、JFR 和 JVMTI 对象分配或锁事件具有完全一致的采样方式。

---

## 11. 栈展开与符号解析

### 11.1 栈帧类型

统一定义：

- Java Frame。
- Native Frame。
- JVM Internal Frame。
- Kernel Frame。
- Unknown Frame。

### 11.2 栈帧数据

```text
ProfileFrame
├── Frame Type
├── Method Identity
├── Symbol
├── Module
├── Address
├── Source Location
├── Bytecode Location
├── Native Symbol
├── Inline Metadata
└── Resolution Status
```

### 11.3 Java 栈

Java 栈帧需要关联：

- Class Identity。
- Method Identity。
- Method Descriptor。
- ClassLoader。
- Bytecode Location。
- Source Location。

不得仅根据方法名称进行身份合并。

### 11.4 Native 栈

Native 栈可能涉及：

- JVM Native Library。
- JDK Native Library。
- JNI Library。
- 第三方动态库。
- 系统库。

必须记录：

- Module Name。
- Build ID（支持时）。
- Symbol Name。
- Address。
- Symbol Resolution Status。

### 11.5 Kernel 栈

Kernel 栈需要满足操作系统权限和符号条件。

无法获得 Kernel 栈时应保留不可用原因。

不能把缺失 Kernel 栈解释为没有内核调用。

### 11.6 JIT 与内联

JIT 内联会影响栈帧呈现。

需要区分：

- Physical Frame。
- Logical Inline Frame。
- Compiled Method。
- Original Java Method。

同一个物理栈帧可能对应多个逻辑 Java 方法。

### 11.7 符号解析

符号解析应支持：

- 已解析。
- 部分解析。
- 未解析。
- 符号缺失。
- 地址未知。
- 模块缺失。
- 内联信息不完整。

符号解析结果必须保留解析器版本和符号文件来源。

---

## 12. 虚拟线程支持

### 12.1 基本要求

Java 虚拟线程必须采用逻辑线程身份模型。

不能将 Virtual Thread 与 Carrier Thread 混为同一线程。

### 12.2 数据要求

Profile 数据尽可能区分：

- Virtual Thread Identity。
- Carrier Thread Identity。
- Mount Time。
- Unmount Time。
- Stack Context。
- Sampling Context。

### 12.3 采集限制

不同 JDK 和 Profiler 对虚拟线程的支持存在差异。

平台必须通过实际能力检测声明：

- 是否可识别虚拟线程。
- 是否可以获取虚拟线程栈。
- 是否可以关联 Carrier Thread。
- 是否支持虚拟线程采样。
- 是否存在 Mount/Unmount 观测盲区。

### 12.4 降级策略

如果采集器只能观察 Carrier Thread：

- 不得将 Carrier Thread 栈直接标记为 Virtual Thread 栈。
- 应保留平台线程视角。
- 将逻辑线程关联标记为缺失。
- 报告虚拟线程观测限制。

---

## 13. Profile 原始文件管理

### 13.1 原始 Artifact

每个 Profile Session 应产生独立 Artifact。

包括：

- Raw Profile。
- Profiler Log。
- Configuration Snapshot。
- Environment Snapshot。
- Symbol Metadata。
- Parser Diagnostics。

### 13.2 文件格式

V1.0 重点支持：

| 格式 | 用途 |
|---|---|
| JFR | JVM 事件和采样 |
| Collapsed Stack | 聚合调用栈 |
| Flame Graph Input | 火焰图输入 |
| perf.data | Linux perf 原始数据 |
| 文本 Profile | 调试和兼容 |
| 自定义中间格式 | 统一数据交换 |

### 13.3 原始数据保留

原始 Profile 必须保留，避免只有解析结果而无法重新分析。

原始数据和标准化数据之间必须存在 Artifact 关联。

### 13.4 文件安全

- 限制文件大小。
- 限制解析时间。
- 校验格式。
- 防止压缩炸弹。
- 防止路径穿越。
- 防止恶意符号文件。
- 禁止不可信文件触发任意代码执行。

---

## 14. 采集资源与性能控制

### 14.1 资源预算

每个 Profile Session 必须定义：

- Maximum Duration。
- Sampling Frequency。
- CPU Budget。
- Native Memory Budget。
- Output Size Limit。
- Event Rate Limit。
- Maximum Stack Depth。

### 14.2 开销分级

| 采集方式 | 风险建议 |
|---|---|
| 低频 CPU Sampling | O1-O2 |
| 常规 CPU Sampling | O2 |
| 高频 CPU Sampling | O3 |
| Wall-clock Sampling | O2-O3 |
| Off-CPU Profiling | O2-O4 |
| Allocation Profiling | O2-O4 |
| Lock Profiling | O2-O4 |
| Hardware Counter Profiling | O2-O4 |

实际风险必须根据采集器、操作系统、目标负载和配置测量。

### 14.3 自动停止

满足以下条件应停止或降级：

- 达到最大持续时间。
- 输出文件达到上限。
- Native Memory 超预算。
- 目标 JVM 退出。
- Profiler 失联。
- 用户取消。
- 采集器异常。
- 系统资源压力过高。

### 14.4 Profiling 开销隔离

性能测试应明确是否开启 Profiler。

开启 Profiler 的结果不能直接与无 Profiling 开销的基线混合比较。

必须记录 Profiling Configuration 和 Overhead Context。

---

## 15. Profiler 冲突管理

### 15.1 冲突类型

- 同一 JVM 重复 CPU Profiler。
- 多个 Agent 同时订阅高频事件。
- JFR Recording 与其他采集器资源竞争。
- perf 事件资源竞争。
- 动态 Attach 冲突。
- 多个采集器同时修改 JVM 诊断状态。

### 15.2 冲突检查

启动前必须执行：

1. 检查现有 Profile Session。
2. 检查目标 JVM 的 Agent 状态。
3. 检查当前 JFR Recording。
4. 检查系统权限。
5. 检查 CPU 和内存预算。
6. 检查底层采样资源。
7. 检查是否存在不兼容组合。

### 15.3 互斥与共享

平台应为每种采集器定义：

- Exclusive。
- Shared。
- Conditional。
- Unsupported。

不能仅因为两个采集器可以同时启动，就认定它们能够无冲突运行。

---

## 16. 统一数据模型

### 16.1 核心实体

```text
Profile
├── Profile Session
├── Profile Recording
├── Profile Sample
├── Sample Weight
├── Stack Trace
├── Stack Frame
├── Profiler Metadata
├── Sampling Configuration
├── Profile Artifact
├── Profile Quality
└── Profile Environment
```

### 16.2 关键字段

| 实体 | 关键字段 |
|---|---|
| Profile Session | session_id、jvm_instance_id、profile_type |
| Profile Recording | recording_id、artifact_id、format |
| Profile Sample | sample_id、timestamp、thread_id |
| Sample Weight | value、unit、source、estimation_method |
| Stack Trace | stack_id、frame_count、completeness |
| Stack Frame | frame_type、method_id、module_id |
| Profiler Metadata | profiler_name、version、configuration |
| Profile Quality | dropped_count、truncated_count、quality_status |

### 16.3 权重语义

至少支持：

- SAMPLE_COUNT。
- ESTIMATED_CPU_TIME。
- ESTIMATED_WALL_TIME。
- ALLOCATION_BYTES_ESTIMATE。
- ALLOCATION_COUNT_ESTIMATE。
- EVENT_COUNT。
- HARDWARE_COUNTER_VALUE。

必须保留单位及来源。

### 16.4 线程关联

线程信息应关联 JPA-02-006。

方法和栈帧信息应关联 JPA-02-007。

Profile 与 Trace/Span 的关联由 JPA-04-009 完成。

### 16.5 时间语义

时间字段必须遵循 JPA-02-011。

不得将：

- Sample Timestamp。
- Sample Period。
- Estimated Duration。
- Event Timestamp。

混为一个统一的无语义时间字段。

---

## 17. 与其他采集器的协作

### 17.1 与 JFR

JFR 提供 JVM 原生事件和部分执行样本。

协作方式：

- 统一 Profile Session。
- 共享 JVMInstance 身份。
- 分别保存原始 Recording。
- 统一标准化数据。
- 保留各自采样和事件语义。

### 17.2 与 JMX

JMX 用于提供：

- Process CPU Load（可用时）。
- Thread CPU Time（可用时）。
- JVM 内存指标。
- GC 指标。
- 类加载指标。
- 线程数量。

这些指标可为 Profile 提供运行上下文。

### 17.3 与 JVMTI

JVMTI 主要用于：

- 特定事件观测。
- 方法元数据。
- 类生命周期。
- 线程信息。
- 特定对象与监视器能力。

不建议使用 MethodEntry/MethodExit 自行构建全量 CPU Profiler。

### 17.4 与 OpenTelemetry

Profile 与 Trace/Span 之间的关联可使用：

- 时间区间。
- Thread Identity。
- Trace Context（可获得时）。
- Span Context。
- 业务请求标识。

不能因为 Profile 和 Trace 时间重叠就推断某个方法导致了某个 Span 的延迟。

---

## 18. Rust 技术实现

### 18.1 模块建议

```text
jpa-profiler
├── profiler-api
├── profiler-registry
├── profiler-manager
├── profiler-session
├── profiler-async-profiler
├── profiler-jfr
├── profiler-linux-perf
├── profiler-parser
├── profile-normalizer
├── profile-artifact
├── profile-quality
└── profile-model
```

### 18.2 依赖边界

- `profiler-api` 定义公共接口。
- `profiler-registry` 管理采集器注册。
- `profiler-manager` 管理任务。
- `profiler-async-profiler` 负责 async-profiler 集成。
- `profiler-jfr` 负责 JFR Profile 数据解析。
- `profiler-linux-perf` 负责 perf 数据接入。
- `profiler-parser` 负责格式解析。
- `profile-normalizer` 负责统一模型转换。
- `profile-artifact` 负责文件和元数据管理。
- `profile-quality` 负责数据质量评估。

### 18.3 外部进程管理

对于独立 Profiler 进程或命令行工具，应采用受控进程管理：

- 固定可执行文件路径。
- 参数白名单。
- 不拼接任意 Shell 字符串。
- 标准输出和错误输出分离。
- 进程超时。
- 进程取消。
- 退出码检查。
- 子进程清理。
- 制品校验。

### 18.4 版本兼容

每个 Adapter 必须声明：

- 最低版本。
- 最高验证版本。
- 运行时版本检测。
- 参数兼容性。
- 输出格式兼容性。

不能只根据文件扩展名判断 Profile 格式。

---

## 19. SQLite 与文件存储

### 19.1 存储原则

SQLite 存储结构化元数据。

原始 Profile 文件存储在文件系统。

大型样本数据可考虑 Arrow / Parquet 等列式格式，是否采用由实际数据量和分析性能决定。

### 19.2 建议表

| 表名 | 用途 |
|---|---|
| profile_session | Profile 会话 |
| profiler_registry | 采集器信息 |
| profiler_capability | 采集器能力 |
| profile_recording | Recording 元数据 |
| profile_artifact | 原始文件 |
| profile_configuration | 采样配置 |
| profile_quality | 数据质量 |
| profile_environment | 环境快照 |
| profile_import_task | 离线导入任务 |

### 19.3 文件组织

```text
profiles/
└── {jvm_instance_id}/
    └── {profile_session_id}/
        ├── manifest.json
        ├── raw/
        │   ├── profile.jfr
        │   └── perf.data
        ├── normalized/
        │   └── profile.arrow
        ├── symbols/
        └── logs/
```

### 19.4 数据保留

支持：

- 原始文件保留期限。
- 标准化数据保留期限。
- 诊断报告保留期限。
- 用户主动归档。
- 用户主动删除。
- 文件校验与完整性检查。

---

## 20. 测试与验收

### 20.1 功能测试

- async-profiler CPU Profile。
- async-profiler Wall-clock Profile。
- JFR Execution Sample。
- Linux perf 数据导入。
- Profile Session 生命周期。
- 原始 Artifact 管理。
- 栈帧解析。
- 权重解析。
- Profile 数据标准化。

### 20.2 兼容性测试

| JDK | 测试要求 |
|---|---|
| Java 8 | 基础兼容 |
| Java 11 | 基础兼容 |
| Java 17 | 完整兼容性验证 |
| Java 21 | 虚拟线程能力验证 |
| Java 25 | 最新目标版本兼容验证 |

应以实际 JDK 和采集器组合为单位维护兼容矩阵。

### 20.3 平台测试

- Linux x86_64。
- Linux aarch64。
- macOS arm64。
- macOS x86_64。
- Windows x86_64。

各平台的采集能力不要求完全相同，但必须明确声明差异。

### 20.4 性能测试

测试：

- Profiler 自身 CPU 开销。
- 目标 JVM CPU 开销变化。
- 目标 JVM 延迟变化。
- Native Memory。
- Profile 文件增长速率。
- 解析吞吐量。
- 大型 Profile 导入时间。
- 多会话并发影响。

### 20.5 验收标准

1. 支持统一 Profiler Adapter。
2. 支持 async-profiler 集成。
3. 支持 JFR Profile 数据接入。
4. 支持 Linux perf 数据导入。
5. 支持 CPU Profile。
6. 支持 Wall-clock Profile。
7. 为 Off-CPU、Allocation、Lock Profile 提供独立类型和能力声明。
8. 支持原始 Profile 文件保存。
9. 支持统一 Profile 数据模型。
10. 支持采样权重和单位保留。
11. 支持 Java、Native 和 Kernel 栈帧建模。
12. 支持虚拟线程观测能力声明。
13. 支持采集开销控制。
14. 支持丢样和数据质量报告。
15. 不将样本数量解释为精确调用次数。
16. 不将 Wall-clock 时间解释为 CPU 时间。
17. 不将 Off-CPU 时间直接解释为锁等待时间。
18. 不将不同采集器的原始权重未经归一化直接合并。

---

## 21. 版本演进

### V1.0

- async-profiler 集成。
- JFR Profile 接入。
- CPU Profile。
- Wall-clock Profile。
- Profile Session。
- 原始文件管理。
- 统一 Profile 模型。
- 基础栈解析。
- 资源控制。

### V1.1

- Linux perf 深度集成。
- Off-CPU Profile。
- Native/Kernel Stack 增强。
- 虚拟线程采样增强。
- Allocation Profile 增强。

### V1.2

- Lock Profile 增强。
- 多 Profile 联合采集。
- Profile 差分预处理。
- 符号服务。
- 大型 Profile 高性能解析。

### V2.0

- 多平台系统级 Profiler 统一集成。
- 硬件计数器分析。
- 更完整的 eBPF 数据接入。
- 高级 Profile 与 Trace 关联。
- 自适应采样策略。

---

## 22. 规范总结

本规范确定以下决策：

1. 采用多 Profiler Adapter 架构。
2. async-profiler 是 V1.0 JVM CPU Profiling 的核心集成工具。
3. JFR 作为 JVM 原生事件和执行样本来源。
4. Linux perf 提供系统级性能分析补充能力。
5. CPU、Wall-clock、Off-CPU、Allocation 和 Lock Profile 必须保持语义独立。
6. Profile Sample 不等于方法调用。
7. Sample Weight 必须保留原始单位和来源。
8. 栈帧必须支持 Java、Native、JVM Internal 和 Kernel 类型。
9. 虚拟线程与 Carrier Thread 必须分别建模。
10. 原始 Profile 文件必须保留。
11. Profiler Adapter、Parser 和 Analyzer 必须分层。
12. 采集开销和数据质量必须进入统一管理体系。

**本规范为平台建立了统一的 Profiling 采集基础，使不同 Profiler 的原始数据能够在保留语义和来源的前提下进入统一分析引擎。**