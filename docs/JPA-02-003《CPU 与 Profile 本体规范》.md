# JPA-02-003《CPU 与 Profile 本体规范》

**文档编号**：JPA-02-003  
**文档名称**：CPU 与 Profile 本体规范  
**版本**：V1.0  
**状态**：初稿  
**所属系列**：JPA-02 领域本体与数据模型  
**上位规范**：JPA-02-001《JVM 性能分析领域本体规范》  
**关联规范**：JPA-02-002《JVM 实例与运行环境本体规范》  
**适用产品**：Java Performance Intelligence Platform

---

## 1. 编写目的

本规范定义 Java/JVM 性能分析平台中 CPU 资源观测、CPU 时间统计、Profile 采样、调用栈和性能剖析结果的领域本体。

目标是建立统一的 CPU 与 Profile 语义模型，使不同操作系统、JDK 版本和采集器产生的数据能够被规范化、存储、聚合、比较和关联分析。

本规范重点解决以下问题：

1. CPU 资源及其层级关系如何表达。
2. CPU Usage、CPU Time、Wall-clock Time 如何区分。
3. Profile、Profile Session、Sample、Stack 和 Frame 如何建模。
4. 不同采样机制和权重如何统一表达。
5. 平台线程、虚拟线程和载体线程如何区分。
6. 方法栈帧如何与类、方法及 ClassLoader 建立身份关系。
7. 火焰图、调用树和 Profile 差分如何保持正确语义。
8. Profile 数据如何与 Trace、GC、锁、线程和 JVM 事件关联。
9. 如何表达采样缺失、栈截断、符号解析失败和统计误差。

## 2. 规范范围

### 2.1 包含范围

| 范围 | 内容 |
|---|---|
| CPU 资源 | CPU Socket、Core、Logical Processor、CPU Resource Limit |
| CPU 观测 | CPU Usage、CPU Time、Process CPU、Thread CPU |
| Profile 会话 | Profile、Profile Session、Profile Recording |
| 采样数据 | Profile Sample、Sample Weight、Sample Type |
| 调用栈 | Stack Trace、Stack、Frame |
| 线程关联 | Platform Thread、Virtual Thread、Carrier Thread |
| 聚合分析 | Self、Total、调用树、火焰图 |
| 差分分析 | Profile Baseline、Profile Comparison |
| 数据质量 | 丢样、截断、符号缺失、采样误差 |
| 来源溯源 | Collector、采样配置、环境元数据 |

### 2.2 不包含范围

以下内容由其他规范负责：

- CPU 采集业务流程：JPA-01-003。
- CPU Profiler 集成：JPA-03-006。
- Profile 分析算法：JPA-04-002。
- 火焰图分析与渲染：JPA-04-003。
- 线程与锁分析：JPA-04-007。
- 方法身份与类模型：JPA-02-007。
- 时间与跨数据源关联：JPA-02-011。
- 统一性能数据模型：JPA-02-012。

本规范定义领域概念及其关系，不直接规定最终 SQLite 表结构或 Rust 具体实现。

## 3. 设计原则

### 3.1 观测语义优先

所有 CPU 和 Profile 数据必须保留其原始观测语义。

不能将以下概念直接互换：

- CPU Usage 与 CPU Time。
- CPU Time 与 Wall-clock Time。
- CPU Sample 与方法调用次数。
- Profile Sample Count 与真实执行次数。
- Wall-clock Sample Weight 与 CPU 消耗时间。

### 3.2 原始数据与派生数据分离

必须区分：

1. 原始采集数据。
2. 标准化后的领域数据。
3. 统计聚合数据。
4. 分析推导结果。
5. 可视化数据。

派生数据必须保留其输入数据引用、算法版本和计算参数。

### 3.3 采集器语义不可丢失

不同采集器可能具有不同的：

- 采样触发机制。
- 采样间隔。
- 样本权重。
- 栈展开能力。
- 时间精度。
- 线程识别方式。
- 丢样报告能力。

统一模型不得通过强制转换掩盖这些差异。

### 3.4 统计结果必须可解释

所有估算指标必须能够追溯：

- 原始样本。
- 样本权重。
- 采样策略。
- 估算算法。
- 数据质量。
- 统计误差或不确定性。

---

## 4. CPU 领域本体

### 4.1 CPU 资源层级

CPU 资源本体描述目标运行环境中可用的处理器资源。

核心概念：

| 概念 | 定义 |
|---|---|
| CPU | 处理器资源的逻辑或物理抽象 |
| CPU Socket | 物理处理器插槽 |
| CPU Core | 处理器核心 |
| Logical Processor | 操作系统可调度的逻辑处理器 |
| CPU Topology | CPU Socket、Core、Logical Processor 之间的拓扑 |
| CPU Resource Limit | 运行主体可使用的 CPU 资源上限 |
| CPU Affinity | 运行主体或线程允许使用的 CPU 集合 |

典型关系：

```mermaid
graph TD
    Host[Host]
    Socket[CPU Socket]
    Core[CPU Core]
    LP[Logical Processor]
    Container[Container]
    Limit[CPU Resource Limit]
    Process[Process]

    Host --> Socket
    Socket --> Core
    Core --> LP
    Host --> Container
    Container --> Limit
    Container --> Process
```

需要注意：

- Logical Processor 不等同于物理 Core。
- CPU 拓扑可能因虚拟化环境而不完整。
- 容器 CPU 配额不等于宿主机 CPU 核数。
- JVM 可见 CPU 数量可能受到容器限制和 JVM 资源感知机制影响。
- CPU Affinity 是调度约束，不代表 CPU 实际使用量。

### 4.2 CPU Capacity

**CPU Capacity** 表示某个运行主体在指定时间范围内可使用的处理器计算资源能力。

属性建议：

| 属性 | 说明 |
|---|---|
| capacity_value | 资源容量数值 |
| capacity_unit | 单位，例如 logical_processors |
| effective_processors | 有效可用处理器数量 |
| quota | CPU 配额 |
| period | 配额周期 |
| affinity_set | 可用 CPU 集合 |
| source | 资源信息来源 |
| observed_at | 观测时间 |

CPU Capacity 可能来源于：

- 操作系统。
- 容器运行时。
- cgroup。
- JVM Runtime。
- 虚拟机管理层。

不同来源的 Capacity 可能存在差异，必须保留来源信息。

### 4.3 CPU Usage

**CPU Usage** 表示指定主体在一个时间区间内对 CPU 资源的使用程度。

其本质是区间统计指标，而不是瞬时执行时间。

建议属性：

| 属性 | 说明 |
|---|---|
| usage_value | 使用率数值 |
| usage_unit | percent 或 ratio |
| interval_start | 统计区间开始时间 |
| interval_end | 统计区间结束时间 |
| cpu_time_delta | 区间 CPU 时间增量 |
| capacity_reference | 对应 CPU Capacity |
| normalization_mode | 使用率归一化方式 |

必须区分两种常见口径：

1. **单逻辑处理器归一化**：100% 表示一个逻辑处理器被完全占用。
2. **整体容量归一化**：100% 表示运行主体可用的全部 CPU 容量被完全占用。

例如，四个逻辑处理器上持续占用两个处理器：

- 单核归一化：200%。
- 四核总容量归一化：50%。

这两种结果并不矛盾，只是统计口径不同。

统一模型必须记录 `normalization_mode`，不能将不同口径直接比较。

### 4.4 CPU Time

**CPU Time** 表示处理器实际执行某个主体任务所累计消耗的处理器时间。

核心概念：

| 概念 | 定义 |
|---|---|
| Process CPU Time | 进程累计 CPU 时间 |
| Thread CPU Time | 线程累计 CPU 时间 |
| User CPU Time | 用户态 CPU 时间 |
| System CPU Time | 内核态 CPU 时间 |
| CPU Time Delta | 两次观测之间的 CPU 时间增量 |

CPU Time 是累计量或时间增量，不是墙上时钟时间。

例如：

- 某线程执行了 2 秒 CPU 工作，CPU Time 约为 2 秒。
- 某线程运行 2 秒，但大部分时间等待 I/O，其 CPU Time 可能远小于 2 秒。
- 多线程并行执行时，进程 CPU Time 可以大于相同区间的 Wall-clock Time。

CPU Time 必须保留测量对象、统计区间、单位和数据来源。

### 4.5 Wall-clock Time

**Wall-clock Time** 表示现实时间轴上两个时间点之间经过的时间。

它可以包括：

- CPU 执行时间。
- 锁等待时间。
- I/O 等待时间。
- 调度等待时间。
- 线程挂起时间。
- 其他非运行时间。

Wall-clock Time 不能直接当作 CPU 消耗时间。

### 4.6 Runnable Time

Runnable Time 表示线程处于可运行状态的时间。

但必须区分：

- 正在处理器上运行。
- 已具备运行条件，但等待操作系统调度。

Java Thread State 中的 RUNNABLE 也不能直接等同于正在消耗 CPU。

因此，Runnable Time 不应在没有操作系统调度证据的情况下直接转换为 CPU Time。

### 4.7 Blocked / Waiting Time

定义：

| 概念 | 定义 |
|---|---|
| Blocked Time | 等待获取特定同步资源的时间 |
| Waiting Time | 主动等待其他条件或通知的时间 |
| Timed Waiting Time | 有时间限制的等待时间 |
| I/O Waiting Time | 等待 I/O 完成的时间 |
| Scheduler Waiting Time | 可运行但尚未获得处理器的时间 |

这些时间属于线程运行状态和等待行为分析范畴。

不能将所有等待时间统一标记为 Blocked Time。

---

## 5. Profile 领域本体

### 5.1 Profile

**Profile** 表示一个性能剖析数据集合，包含采集配置、采样记录、调用栈、聚合结果和质量信息。

Profile 是分析数据资产，不等同于一次采集操作。

核心属性：

| 属性 | 说明 |
|---|---|
| profile_id | Profile 唯一标识 |
| profile_name | 名称 |
| profile_type | Profile 类型 |
| target_runtime | 目标 JVM 实例 |
| collection_mode | 采集模式 |
| start_time | 开始时间 |
| end_time | 结束时间 |
| collector | 采集器 |
| collector_version | 采集器版本 |
| data_status | 数据状态 |
| quality_summary | 数据质量摘要 |

### 5.2 Profile Session

**Profile Session** 表示一次具有明确目标、采集策略和生命周期的剖析会话。

一个 Session 可以产生一个或多个 Recording。

关系：

```mermaid
graph TD
    Profile[Profile]
    Session[Profile Session]
    Recording[Profile Recording]
    Sample[Profile Sample]
    Result[Profile Analysis Result]

    Profile --> Session
    Session --> Recording
    Recording --> Sample
    Profile --> Result
```

Profile Session 属性：

- session_id
- target_runtime_id
- profile_type
- start_time
- end_time
- requested_duration
- actual_duration
- sampling_policy
- resource_budget
- authorization_context
- session_status

Session 状态应支持：

- CREATED
- AUTHORIZED
- RUNNING
- STOPPING
- COMPLETED
- PARTIAL
- FAILED
- CANCELLED
- TIMEOUT

### 5.3 Profile Recording

Recording 是一次具体的采集记录。

它可能来自：

- JFR Recording。
- async-profiler 输出。
- perf 记录。
- JVMTI 采集结果。
- 其他兼容采样器。

Recording 必须保留：

- 原始文件引用。
- 文件格式。
- 采集器及版本。
- 采集参数。
- 原始采样频率。
- 时间范围。
- 数据完整性。
- 解析器版本。
- 解析状态。

同一个 Session 可以包含多个 Recording，例如不同 Profile 类型的并行采集，但它们必须保留独立的采集语义。

### 5.4 Profile 类型

| 类型 | 主要观测对象 | 主要用途 |
|---|---|---|
| CPU Sampling | 正在消耗 CPU 的调用栈 | CPU 热点分析 |
| Wall-clock Sampling | 采样时刻的线程调用栈 | 等待、阻塞及延迟分析 |
| Allocation Sampling | 对象分配事件或样本 | 分配热点分析 |
| Lock / Contention Sampling | 锁竞争相关事件或样本 | 锁竞争分析 |
| Off-CPU Profiling | 线程未运行期间的状态及栈 | 等待与调度分析 |
| Native Profiling | Native 调用栈 | JNI、Native 库分析 |
| Mixed Profiling | JVM 与 Native 混合调用栈 | 跨运行时分析 |

注意：

1. 这些类型是领域语义分类，不代表每个采集器都支持全部类型。
2. Wall-clock Sampling 不能被解释为 CPU Sampling。
3. Allocation Sampling 可能是事件采集，也可能是统计抽样。
4. Lock Profiling 可能采集锁竞争事件，而不是定期采样。
5. Off-CPU 数据可能依赖操作系统调度事件，不能仅凭普通线程栈采样构造。
6. Mixed Profiling 必须标记栈帧所属执行环境。

### 5.5 Sample Type

Sample Type 描述单条样本的观测性质。

建议定义：

- CPU_SAMPLE
- WALL_CLOCK_SAMPLE
- ALLOCATION_SAMPLE
- LOCK_CONTENTION_SAMPLE
- OFF_CPU_SAMPLE
- CUSTOM_SAMPLE

必须同时保留原始采集器的事件类型，不能仅依赖标准化枚举。

---

## 6. Profile Sample 本体

### 6.1 Profile Sample

**Profile Sample** 表示在某个采样时刻或采样区间内观测到的性能状态。

核心属性：

| 属性 | 说明 |
|---|---|
| sample_id | 样本标识 |
| recording_id | 所属 Recording |
| sample_type | 样本类型 |
| sample_timestamp | 采样时间 |
| sample_interval | 采样区间 |
| thread_reference | 关联线程 |
| stack_reference | 关联调用栈 |
| weight_value | 原始或标准化权重 |
| weight_unit | 权重单位 |
| weight_semantics | 权重语义 |
| source_sample_id | 原始样本标识 |
| sample_quality | 样本质量 |

样本必须具备来源身份和所属 Recording。

### 6.2 Sample 的语义边界

Sample 是一次观测，不是一次精确方法调用。

因此：

- 1000 个 CPU Sample 不代表执行了 1000 次方法调用。
- 1000 个 Wall-clock Sample 不代表线程运行了 1000 个时间单位。
- Allocation Sample 不必然等于全部对象分配事件。
- Sample Count 不能直接转换为精确 Invocation Count。

若需要精确调用次数，应通过适当的事件插桩、方法计数器或其他具备明确计数语义的观测机制获得。

### 6.3 Sample Weight

Sample Weight 表示样本在统计聚合中对应的权重。

建议属性：

| 属性 | 说明 |
|---|---|
| weight_value | 数值 |
| weight_unit | ns、us、ms、bytes、count 等 |
| weight_semantics | 权重含义 |
| weight_origin | 原始或估算 |
| estimation_method | 估算方法 |
| uncertainty | 不确定性 |
| confidence | 可信度 |

常见权重语义：

- SAMPLE_COUNT：样本计数。
- CPU_TIME_ESTIMATE：估算 CPU 时间。
- WALL_TIME_ESTIMATE：估算墙上时间。
- ALLOCATION_BYTES_ESTIMATE：估算分配字节数。
- CONTENTION_TIME_ESTIMATE：估算竞争等待时间。
- EVENT_COUNT：事件计数。

不能把所有 Sample Weight 统一解释为时间。

### 6.4 Sampling Interval

Sampling Interval 表示采样触发之间的时间间隔。

必须区分：

- Configured Interval：配置的采样间隔。
- Actual Interval：实际观测间隔。
- Average Interval：平均采样间隔。
- Sampling Period：采样周期。
- Sample Duration：单次样本代表的时间范围。

实际采样可能受到系统调度、采集器实现和事件丢失影响，因此配置间隔不等于实际间隔。

### 6.5 样本权重估算

当采集器提供明确的权重时，应优先保留原始权重。

当采集器仅提供样本计数时，可以在满足条件的情况下估算权重，但必须记录：

1. 估算公式。
2. 采样频率。
3. 实际采样时间范围。
4. 采样丢失信息。
5. 估算误差。
6. 估算算法版本。

例如，若固定频率采样器以近似固定间隔采样，可以使用：

\[
W \approx N \times \Delta t
\]

其中：

- \(W\)：估算权重。
- \(N\)：样本数量。
- \(\Delta t\)：估算采样间隔。

该公式只适用于采样机制和权重语义满足假设的场景。

不得将该估算视为精确执行时间。

---

## 7. Stack Trace 与 Frame 本体

### 7.1 Stack Trace

Stack Trace 表示某次观测中的调用栈结构。

核心属性：

- stack_id
- recording_id
- sample_id
- thread_id
- frame_count
- stack_depth
- stack_status
- truncation_reason
- symbolization_status

Stack Trace 可以包含 JVM、Native、Kernel 等不同执行环境的栈帧。

### 7.2 Frame

Frame 表示调用栈中的一个执行帧。

Frame 是调用栈结构中的位置实例，不等同于方法定义。

建议属性：

| 属性 | 说明 |
|---|---|
| frame_id | 栈帧标识 |
| frame_index | 栈帧顺序 |
| frame_type | 栈帧类型 |
| symbol_name | 解析出的符号名 |
| method_reference | 关联方法定义 |
| instruction_pointer | 指令地址 |
| source_location | 源码位置 |
| symbolization_status | 符号解析状态 |
| inline_status | 是否为内联帧 |
| frame_origin | JVM、Native、Kernel、Unknown |

### 7.3 Frame 类型

| 类型 | 说明 |
|---|---|
| METHOD_FRAME | Java 方法帧 |
| NATIVE_FRAME | Native 方法或库函数帧 |
| JVM_INTERNAL_FRAME | JVM 内部帧 |
| KERNEL_FRAME | 内核栈帧 |
| RUNTIME_FRAME | 运行时框架帧 |
| UNKNOWN_FRAME | 无法识别的栈帧 |

### 7.4 Frame 身份

方法栈帧不能只使用方法名作为身份。

Java 方法身份应关联：

- Class Identity。
- ClassLoader Identity。
- Class Name。
- Method Name。
- Method Descriptor。
- Bytecode Version 或类版本。
- Code Location。
- Symbol Resolution Status。

对于 Native Frame，应优先关联：

- Module / Library。
- Symbol Name。
- Module Build ID。
- Instruction Offset。
- Symbol File。
- Symbolization Status。

同名方法可能存在于不同 ClassLoader、不同类或不同版本中，不能简单合并。

### 7.5 内联帧

JIT 编译可能将多个 Java 方法内联到一个机器码执行区域。

采集器可能：

- 提供内联帧展开信息。
- 仅提供机器码所属方法。
- 无法还原完整的 Java 调用关系。

因此，必须区分：

- 真实观测到的机器栈帧。
- 通过 JIT 元数据恢复的内联帧。
- 推断得到的调用关系。

推断帧不得伪装成直接观测帧。

### 7.6 栈展开质量

栈展开状态建议包括：

- COMPLETE
- PARTIAL
- TRUNCATED
- SYMBOLIZATION_FAILED
- UNWIND_FAILED
- UNKNOWN

必须保留截断深度、失败原因和未解析地址信息。

---

## 8. 线程与 Profile 关联本体

### 8.1 Thread Reference

Profile Sample 可以关联线程身份。

线程身份至少需要区分：

- JVM Thread Identity。
- OS Thread Identity。
- Thread Name。
- Thread ID。
- Thread Lifecycle。
- Thread Type。

Thread ID 不能单独作为永久身份，因为线程退出后 ID 可能被复用。

### 8.2 平台线程

Platform Thread 通常具有对应的操作系统线程。

应保留 JVM 线程身份与 OS 线程身份的映射关系，并记录映射来源和有效时间范围。

### 8.3 虚拟线程

Virtual Thread 是 JVM 管理的逻辑线程，不应直接等同于操作系统线程。

必须支持以下概念：

- Virtual Thread Identity。
- Carrier Thread Identity。
- Mount Event。
- Unmount Event。
- Logical Thread Execution。
- Carrier Thread Execution。

典型关系：

```mermaid
graph TD
    V[Virtual Thread]
    C1[Carrier Thread A]
    C2[Carrier Thread B]
    S1[Profile Sample]
    S2[Profile Sample]

    V --> S1
    V --> S2
    S1 --> C1
    S2 --> C2
```

虚拟线程可能在不同时间由不同载体线程执行。

因此：

1. 逻辑线程身份与载体线程身份必须分别存储。
2. 载体线程上的样本不能自动归属某个虚拟线程。
3. 只有具备可靠映射证据时，才允许进行虚拟线程归属。
4. 无法确定逻辑线程归属的样本应标记为 Carrier-Only。
5. Mount/Unmount 关系需要时间语义。
6. 虚拟线程的等待与挂载状态应与 CPU 执行状态分开表达。

---

## 9. Profile 指标本体

### 9.1 Self Weight

Self Weight 表示当前栈帧自身对应的样本权重，不包含其下游调用帧的权重。

例如：

```text
A
└── B
    └── C
```

若样本权重归属于叶节点 C：

- C 的 Self Weight 增加。
- B 的 Total Weight 增加。
- A 的 Total Weight 增加。

### 9.2 Total Weight

Total Weight 表示当前栈帧及其调用子树所包含的样本权重。

计算时必须明确调用树方向和聚合规则。

### 9.3 Self Time 与 Total Time

Self Time 和 Total Time 是时间语义指标。

只有当输入数据权重具备时间语义时，才允许将权重解释为时间。

例如：

- CPU Profile 的 Self CPU Time。
- CPU Profile 的 Total CPU Time。
- Wall-clock Profile 的 Self Wall Time。
- Wall-clock Profile 的 Total Wall Time。

不允许将 Sample Count 直接标记为 Time。

### 9.4 指标定义表

| 指标 | 定义 | 注意事项 |
|---|---|---|
| Sample Count | 样本数量 | 不等于方法调用次数 |
| Self Sample Count | 归属于当前帧的样本数量 | 取决于栈聚合规则 |
| Total Sample Count | 当前帧及其子树样本数 | 不代表精确调用数 |
| Self Weight | 当前帧自身权重 | 必须保留权重单位 |
| Total Weight | 当前帧及子树权重 | 需要明确聚合方式 |
| Self CPU Time | 当前帧自身 CPU 时间 | 必须具备 CPU 时间语义 |
| Total CPU Time | 当前帧及调用子树 CPU 时间 | 不等于墙上时间 |
| Self Wall Time | 当前帧自身墙上时间权重 | 不等于 CPU 消耗 |
| Total Wall Time | 当前帧及子树墙上时间权重 | 不能简单累加重叠区间 |
| Invocation Count | 方法调用次数 | 需要独立的计数证据 |

### 9.5 指标聚合约束

以下情况不能直接进行求和：

- 不同 Recording 的重复样本。
- 时间区间重叠的累计计数器。
- 不同线程的重叠 Wall-clock 区间。
- 不同单位的 Sample Weight。
- 不同 Profile Type 的样本。
- 不同统计口径的 CPU Usage。

聚合引擎必须识别指标的单位、范围、时间语义和统计类型。

---

## 10. Profile 聚合本体

### 10.1 聚合维度

Profile 支持以下聚合维度：

- Thread。
- Method。
- Class。
- Package。
- Stack。
- Call Tree。
- Frame Type。
- CPU State。
- Native Module。
- JVM Internal Component。

聚合结果必须记录：

- 聚合维度。
- 聚合键。
- 输入样本集合。
- 聚合算法。
- 权重单位。
- 过滤条件。
- 数据质量摘要。

### 10.2 调用树

调用树是基于 Stack Trace 聚合得到的树状结构。

其作用是表达样本在不同调用路径中的分布。

调用树必须保留：

- Parent Frame。
- Child Frame。
- Stack Depth。
- Self Weight。
- Total Weight。
- Sample Count。
- Aggregation Type。

相同方法可能出现在多个不同调用路径中，因此调用树节点不能只按方法身份全局合并。

### 10.3 反向调用树

反向调用树从叶节点向根节点组织调用路径。

主要用于：

- 查看某方法由哪些调用路径触发。
- 定位公共下游热点。
- 分析共享组件的性能影响。

反向调用树属于 Profile 派生视图，不应修改原始 Stack Trace。

---

## 11. Flame Graph 本体

### 11.1 定义

Flame Graph 是基于调用栈样本及其权重聚合生成的可视化表达。

它不是：

- 时间序列图。
- 精确方法调用次数图。
- 方法执行先后顺序图。
- 单次请求的执行轨迹。

### 11.2 宽度语义

火焰图节点宽度通常表示聚合权重。

权重可能是：

- Sample Count。
- Estimated CPU Time。
- Estimated Wall-clock Time。
- Allocation Weight。
- Contention Weight。

必须在图表元数据中明确标记：

- Profile Type。
- Weight Semantics。
- Weight Unit。
- Aggregation Rule。
- Normalization Mode。

如果宽度表示 Sample Count，就不能在界面上直接标注为 CPU Time。

### 11.3 火焰图节点

Flame Graph Node 应具有：

- node_id
- frame_reference
- parent_node_id
- depth
- self_weight
- total_weight
- weight_unit
- sample_count
- source_stack_count

火焰图节点是聚合视图节点，不是新的方法定义或执行实例。

### 11.4 差异火焰图

差异火焰图必须定义：

- Baseline Profile。
- Comparison Profile。
- Difference Metric。
- Weight Unit。
- Normalization Strategy。
- Compatibility Assessment。

正差值表示指定指标增加，负差值表示减少。

差值不能自动解释为性能退化或优化收益，必须结合负载、环境和统计可信度判断。

---

## 12. Profile 差分本体

### 12.1 Profile Baseline

Profile Baseline 表示用于比较的基准剖析数据。

必须保留：

- Profile Reference。
- Runtime Environment。
- Application Version。
- JDK Version。
- CPU Architecture。
- CPU Capacity。
- Workload Description。
- Collector Version。
- Sampling Policy。
- Profile Type。

### 12.2 Profile Comparison

Profile Comparison 表示两个或多个 Profile 之间的对比分析。

核心属性：

| 属性 | 说明 |
|---|---|
| comparison_id | 对比标识 |
| baseline_profile_id | 基线 Profile |
| candidate_profile_id | 对比 Profile |
| comparison_metric | 对比指标 |
| normalization_mode | 归一化方式 |
| compatibility_status | 可比性状态 |
| difference_value | 差异值 |
| confidence | 可信度 |

### 12.3 可比性约束

以下差异可能导致比较失效或可信度下降：

- CPU 架构不同。
- CPU Capacity 不同。
- JDK 版本不同。
- JVM 参数不同。
- 应用版本不同。
- 负载不同。
- 采样频率不同。
- 采集器不同。
- Profile Type 不同。
- 采样窗口不同。
- 栈展开和符号解析能力不同。

系统应将比较结果分为：

- COMPARABLE：可直接比较。
- COMPARABLE_WITH_WARNING：存在差异，但可以谨慎比较。
- NORMALIZATION_REQUIRED：需要归一化。
- NOT_COMPARABLE：不具备合理可比性。

### 12.4 归一化策略

可选策略：

1. 按采样时长归一化。
2. 按请求数归一化。
3. 按吞吐量归一化。
4. 按有效 CPU Capacity 归一化。
5. 按业务操作数量归一化。

归一化必须具有明确的分母及其来源。

不能通过简单缩放掩盖负载差异。

---

## 13. 采集器与数据来源本体

### 13.1 Collector

Collector 表示产生 Profile 数据的采集器。

建议属性：

- collector_id
- collector_name
- collector_version
- collector_type
- supported_profile_types
- supported_platforms
- supported_jdk_versions
- configuration
- source_format
- capability_metadata

### 13.2 主要采集器

| 采集器 | 主要能力 | 本体要求 |
|---|---|---|
| async-profiler | CPU、Wall-clock、Allocation、Lock 等模式 | 保留事件类型和参数 |
| JFR | JVM 事件及部分采样数据 | 保留 Event Type 和原始时间 |
| perf | OS 层 CPU 和调用栈采样 | 保留硬件事件与符号信息 |
| JVMTI Agent | JVM 运行时观测 | 保留 Agent 版本和事件配置 |
| 自研采样器 | 平台自定义观测 | 明确采样策略和误差模型 |

具体能力应由采集器适配器报告，不允许根据名称假定所有版本都具备相同功能。

### 13.3 Collector Metadata

每个 Recording 必须保留尽可能完整的环境元数据：

- Operating System。
- Kernel Version。
- CPU Architecture。
- CPU Model。
- JDK Vendor。
- JDK Version。
- JVM Implementation。
- JVM Flags。
- Container Runtime。
- CPU Quota。
- CPU Affinity。
- Collector Version。
- Collector Configuration。

元数据缺失时应标记 UNKNOWN 或 NOT_AVAILABLE，不得推测补全。

---

## 14. 时间语义

### 14.1 时间字段

Profile 相关时间至少包括：

- Session Start Time。
- Session End Time。
- Recording Start Time。
- Recording End Time。
- Sample Timestamp。
- Sample Interval Start。
- Sample Interval End。
- Collection Timestamp。
- Processing Timestamp。

### 14.2 时间来源

必须保留：

- Clock Source。
- Clock Domain。
- Timestamp Precision。
- Timestamp Resolution。
- Clock Synchronization Status。
- Clock Uncertainty。

### 14.3 时间关联

Profile 与其他数据源进行时间关联时，必须考虑：

- 采集器时间基准。
- JVM 时钟与操作系统时钟。
- 时钟漂移。
- 时间戳精度。
- 采样时间与事件发生时间的区别。
- 采集延迟与数据处理延迟。

跨数据源时间关联规则由 JPA-02-011 定义。

不得仅因为两个事件时间重叠，就认定它们存在因果关系。

---

## 15. 与其他领域本体的关系

### 15.1 与 JVM 实例和运行环境

Profile 必须关联一个明确的 JVMInstance 或明确标记目标身份未知。

一个 JVMInstance 可以拥有多个 Profile Session。

Profile 数据必须保留采集期间的运行环境快照引用。

### 15.2 与线程本体

Profile Sample 可以关联线程。

线程身份必须考虑线程生命周期和 ID 复用。

虚拟线程与载体线程的映射必须具有时间有效性和来源证据。

### 15.3 与方法本体

Method Frame 可以关联 JPA-02-007 定义的 Method。

关联必须依据类身份、ClassLoader、方法描述符及代码位置等信息。

方法名称只能作为展示信息，不能作为唯一关联键。

### 15.4 与 Trace / Span

Profile Sample 可以与 Trace 或 Span 建立关联，但必须区分：

- 直接上下文传播证据。
- 线程与时间关联。
- 统计相关性。
- 推断关联。

不能将一个时间区间内的全部 CPU 样本自动归属某个 Span。

### 15.5 与 GC 事件

Profile 可以与 GC Event 进行时间关联，用于分析：

- GC 前后的 CPU 变化。
- GC 工作线程 CPU 消耗。
- GC 与应用线程的资源竞争。
- GC 期间的线程行为。

关联必须区分 GC 线程自身消耗与应用线程受到的影响。

### 15.6 与锁分析

Profile 可以关联锁竞争数据，用于分析：

- 锁相关方法热点。
- 锁竞争期间的线程状态。
- 锁等待与 CPU 消耗之间的关系。
- 锁竞争引发的吞吐量变化。

Wall-clock Profile 的等待样本不能直接作为锁竞争证据。

### 15.7 与 JVM 内部事件

Profile 可以关联：

- JIT Compilation。
- Deoptimization。
- Safepoint。
- VM Operation。
- Class Loading。
- JVM Internal Thread Events。

需要保留时间、线程、事件来源及关联置信度。

---

## 16. 数据质量本体

### 16.1 质量维度

| 维度 | 说明 |
|---|---|
| Completeness | 数据完整性 |
| Sampling Loss | 采样丢失 |
| Stack Completeness | 调用栈完整性 |
| Symbolization Quality | 符号解析质量 |
| Timestamp Quality | 时间戳质量 |
| Thread Attribution | 线程归属准确性 |
| Weight Reliability | 权重可靠性 |
| Environment Completeness | 环境元数据完整性 |

### 16.2 典型质量问题

#### 16.2.1 丢样

采样器可能因系统负载、缓冲区溢出或处理延迟丢失样本。

必须记录：

- 丢样数量。
- 丢样比例。
- 丢样原因。
- 是否可估算。
- 估算方式。

不能默认所有采样器都能准确报告丢样数量。

#### 16.2.2 栈截断

调用栈可能因深度限制、栈展开失败或平台限制而不完整。

必须保留截断状态和原因。

#### 16.2.3 符号缺失

Native 或 Kernel 地址可能无法解析。

应保留原始地址、模块信息和解析状态。

#### 16.2.4 JIT 内联

内联可能改变机器栈与 Java 方法调用关系。

不能将缺失的 Java 方法帧自动推断为真实调用。

#### 16.2.5 线程归属不确定

当采样数据无法可靠关联虚拟线程时，应标记归属不确定，而不是使用载体线程名称替代。

#### 16.2.6 时钟误差

跨来源时间误差可能导致事件关联错误。

必须将时间不确定性传递到关联结果中。

---

## 17. 领域关系定义

### 17.1 核心关系表

| 主体 | 关系 | 客体 | 基数 | 说明 |
|---|---|---|---|---|
| Host | HAS_CPU_SOCKET | CPU Socket | 1:N | 主机处理器插槽 |
| CPU Socket | HAS_CORE | CPU Core | 1:N | 插槽包含核心 |
| CPU Core | HAS_LOGICAL_PROCESSOR | Logical Processor | 1:N | 核心包含逻辑处理器 |
| Runtime Environment | HAS_CPU_CAPACITY | CPU Capacity | 1:N | 不同时刻或来源的容量观测 |
| JVM Instance | HAS_PROFILE_SESSION | Profile Session | 1:N | JVM 产生的剖析会话 |
| Profile Session | PRODUCES | Recording | 1:N | 会话产生采集记录 |
| Recording | CONTAINS | Profile Sample | 1:N | Recording 包含样本 |
| Profile Sample | OBSERVES | Stack Trace | 0..1:1 | 样本关联调用栈 |
| Stack Trace | CONTAINS | Frame | 1:N | 调用栈包含栈帧 |
| Frame | REFERENCES | Method | 0..1:1 | Java 方法关联 |
| Profile Sample | ATTRIBUTED_TO | Thread | 0..1:1 | 样本线程归属 |
| Profile Comparison | USES_BASELINE | Profile | 1:1 | 对比基线 |
| Profile Comparison | USES_CANDIDATE | Profile | 1:1 | 对比对象 |
| Profile | HAS_ANALYSIS_RESULT | Analysis Result | 1:N | 派生分析结果 |

### 17.2 关系属性

以下关系必须支持时间与来源属性：

- ATTRIBUTED_TO。
- REFERENCES。
- CORRELATED_WITH。
- MAPPED_TO。
- DERIVED_FROM。

关系属性至少包括：

| 属性 | 说明 |
|---|---|
| relation_id | 关系标识 |
| source_id | 主体标识 |
| target_id | 客体标识 |
| relation_type | 关系类型 |
| confidence | 关联置信度 |
| evidence_reference | 证据引用 |
| valid_from | 有效开始时间 |
| valid_to | 有效结束时间 |
| provenance | 来源信息 |
| derivation_method | 推导方式 |

### 17.3 反向关系

应支持：

- CPU Socket → Host。
- CPU Core → CPU Socket。
- Logical Processor → CPU Core。
- Recording → Profile Session。
- Profile Sample → Recording。
- Frame → Stack Trace。
- Method → Frame。
- Thread → Profile Sample。

反向关系应由同一关系事实推导，不应在存储中创建互相矛盾的独立事实。

---

## 18. 一致性约束

### 18.1 身份约束

1. Profile ID 必须唯一。
2. Session ID 必须唯一。
3. Recording ID 必须唯一。
4. Sample ID 必须在所属数据域内唯一。
5. Frame 身份不能只由方法名称确定。
6. 线程 ID 必须结合线程生命周期使用。

### 18.2 时间约束

1. Session End Time 不得早于 Start Time。
2. Recording 时间范围应处于对应 Session 范围内，例外情况必须显式标记。
3. Sample Timestamp 应能够定位到对应 Recording 的时间范围，边界误差必须记录。
4. 时间单位必须明确。
5. 不同 Clock Domain 的时间不得未经转换直接比较。

### 18.3 权重约束

1. Weight 必须声明单位。
2. Weight 必须声明语义。
3. 原始权重不得被派生权重覆盖。
4. Sample Count 不得自动转换为 Invocation Count。
5. Wall-clock Weight 不得标记为 CPU Time。
6. 不同单位和不同语义的权重不得直接相加。

### 18.4 调用栈约束

1. Frame 顺序必须明确。
2. Frame 必须标记类型。
3. 栈截断必须能够表达。
4. 符号解析失败不得删除原始地址。
5. 内联帧必须标记来源。
6. 推断帧不得伪装为直接采集帧。

### 18.5 线程约束

1. 虚拟线程与载体线程必须区分。
2. 线程归属必须具有证据。
3. 线程映射必须支持有效时间范围。
4. 无法归属的样本不得强制分配给某个线程。

### 18.6 比较约束

1. Profile Comparison 必须引用明确的基线和对比数据。
2. 不同 Profile Type 不得默认比较。
3. 不同权重单位不得直接比较。
4. 环境差异必须进入可比性评估。
5. 差分结果必须保留归一化策略和算法版本。

---

## 19. Rust 类型体系映射建议

本节仅定义领域对象映射方向，不限制具体代码组织。

### 19.1 基础标识

建议使用强类型 ID，避免字符串混用：

```rust
struct ProfileId(String);
struct ProfileSessionId(String);
struct RecordingId(String);
struct SampleId(String);
struct StackTraceId(String);
struct FrameId(String);
struct ThreadIdentityId(String);
struct MethodIdentityId(String);
```

### 19.2 CPU 时间与使用率

```rust
struct CpuTime {
    value_ns: u64,
    scope: CpuTimeScope,
    source: DataSourceRef,
}

enum CpuTimeScope {
    Process,
    Thread,
    User,
    System,
}

struct CpuUsage {
    value: f64,
    unit: CpuUsageUnit,
    normalization: CpuNormalization,
    interval: TimeInterval,
}

enum CpuUsageUnit {
    Ratio,
    Percent,
}

enum CpuNormalization {
    SingleLogicalProcessor,
    TotalAvailableCapacity,
    Unknown,
}
```

### 19.3 Profile 样本

```rust
struct ProfileSample {
    id: SampleId,
    recording_id: RecordingId,
    sample_type: SampleType,
    timestamp: Timestamp,
    thread: Option<ThreadReference>,
    stack: Option<StackTraceId>,
    weight: Option<SampleWeight>,
    quality: SampleQuality,
}

enum SampleType {
    Cpu,
    WallClock,
    Allocation,
    LockContention,
    OffCpu,
    Custom(String),
}

struct SampleWeight {
    value: f64,
    unit: WeightUnit,
    semantics: WeightSemantics,
    origin: WeightOrigin,
}

enum WeightSemantics {
    SampleCount,
    CpuTimeEstimate,
    WallTimeEstimate,
    AllocationBytesEstimate,
    ContentionTimeEstimate,
    EventCount,
    Custom(String),
}

enum WeightOrigin {
    Raw,
    Estimated,
    Derived,
}
```

### 19.4 调用栈

```rust
struct StackTrace {
    id: StackTraceId,
    frames: Vec<StackFrame>,
    status: StackStatus,
}

struct StackFrame {
    id: FrameId,
    index: u32,
    frame_type: FrameType,
    method: Option<MethodIdentityId>,
    symbol: Option<String>,
    instruction_pointer: Option<u64>,
    symbolization: SymbolizationStatus,
    inline_status: InlineStatus,
}

enum FrameType {
    Method,
    Native,
    JvmInternal,
    Kernel,
    Runtime,
    Unknown,
}
```

### 19.5 设计约束

Rust 类型实现应遵循：

1. 使用不同类型表达不同时间语义。
2. 使用枚举表达明确的权重和样本类型。
3. 不以普通 `f64` 代替全部指标语义。
4. 对不确定数据使用 `Option` 或明确的 Unknown 类型。
5. 原始数据与标准化数据分离。
6. 领域对象不直接依赖 SQLite 类型。
7. 复杂聚合结果应包含计算元数据。

---

## 20. SQLite 存储映射建议

### 20.1 建议实体

| 实体 | 用途 |
|---|---|
| cpu_resource_snapshot | CPU 资源快照 |
| cpu_usage_observation | CPU Usage 观测 |
| cpu_time_observation | CPU Time 观测 |
| profile | Profile 主体 |
| profile_session | 采集会话 |
| profile_recording | 采集记录 |
| profile_sample | 样本记录 |
| profile_sample_weight | 样本权重 |
| stack_trace | 调用栈 |
| stack_frame | 栈帧 |
| profile_collector | 采集器信息 |
| profile_quality | 数据质量 |
| profile_aggregation | 聚合结果 |
| profile_comparison | 差分结果 |
| profile_source_asset | 原始数据文件引用 |

### 20.2 存储原则

- 高频原始样本允许采用批量写入和分区文件存储。
- SQLite 主要管理索引、元数据、任务、关系和分析结果。
- 大型 Recording 原始文件不应全部写入关系表。
- 调用栈可通过结构化存储和内容寻址降低重复空间。
- 样本与栈的关联必须保留原始 Recording 来源。
- 聚合结果必须记录算法版本和生成时间。
- 对大规模 Profile 样本应支持按 Recording、时间范围和线程检索。

### 20.3 原始与派生数据

建议分层：

```text
Raw Profile Assets
        |
        v
Parsed Profile Records
        |
        v
Normalized Samples / Stacks
        |
        v
Aggregated Profile Data
        |
        v
Analysis Results
        |
        v
Flame Graph / Call Tree / Reports
```

每一层均应可追溯到上游数据。

---

## 21. 与其他 JPA 规范的边界

| 规范 | 负责内容 | 本规范关系 |
|---|---|---|
| JPA-02-001 | 顶层领域本体 | 上位本体 |
| JPA-02-002 | JVM 实例与环境 | 目标运行环境 |
| JPA-02-004 | 内存与对象引用 | 分配 Profile 的后续扩展 |
| JPA-02-005 | GC 事件 | CPU 与 GC 关联 |
| JPA-02-006 | 线程与锁 | 线程和锁竞争语义 |
| JPA-02-007 | 类与方法 | Frame 的方法身份 |
| JPA-02-008 | Trace 与 Span | 跨业务调用关联 |
| JPA-02-009 | JVM 事件 | JFR 与 JVM 内部事件关联 |
| JPA-02-010 | 性能诊断与证据 | Profile 分析结论的证据表达 |
| JPA-02-011 | 时间与关联语义 | 跨来源时间对齐 |
| JPA-02-012 | 统一性能数据模型 | 统一存储和交换模型 |

本规范不定义完整的方法身份结构，不重复定义线程、Trace 和 JVM 事件的全部属性。

---

## 22. 验收标准

本规范的实现至少应满足以下要求：

### 22.1 CPU 语义

- [ ] 区分 CPU Usage 与 CPU Time。
- [ ] 区分 CPU Time 与 Wall-clock Time。
- [ ] 支持不同 CPU Usage 归一化口径。
- [ ] 支持 Process CPU 与 Thread CPU。
- [ ] 能表达 CPU Capacity 和容器 CPU 限制。

### 22.2 Profile 数据

- [ ] 支持 Profile、Session、Recording 和 Sample。
- [ ] 支持多种 Profile Type。
- [ ] 支持原始和估算权重。
- [ ] 保留采集器及版本信息。
- [ ] 保留采样间隔与时间精度。
- [ ] 支持数据质量标记。

### 22.3 调用栈

- [ ] 支持 JVM、Native、Kernel 和 Unknown Frame。
- [ ] 支持栈截断和符号解析状态。
- [ ] 方法栈帧能够关联完整方法身份。
- [ ] 支持 JIT 内联帧来源标记。
- [ ] 支持调用树和反向调用树的聚合基础数据。

### 22.4 线程

- [ ] 支持平台线程和虚拟线程。
- [ ] 支持 Carrier Thread 关联。
- [ ] 支持线程生命周期身份。
- [ ] 不允许无证据地将载体线程样本归属于虚拟线程。

### 22.5 聚合与差分

- [ ] 区分 Self 与 Total。
- [ ] 区分 Sample Count 与 Invocation Count。
- [ ] 火焰图必须显示权重语义和单位。
- [ ] 支持 Profile 可比性判断。
- [ ] 支持差分结果追溯原始 Profile。
- [ ] 不允许跨不同语义单位直接聚合。

### 22.6 可追溯性

- [ ] 所有标准化数据保留来源。
- [ ] 所有派生指标保留计算方法。
- [ ] 关联结果保留证据与置信度。
- [ ] 不确定数据不得被静默转换为确定数据。

---

## 23. 规范结论

JPA-02-003 建立了 CPU 与 Profile 领域的统一语义基础。

本规范确立以下核心约束：

1. CPU Usage、CPU Time、Wall-clock Time 是不同类型的观测指标。
2. Profile Sample 是采样观测，不是精确方法调用记录。
3. Sample Weight 必须具有明确单位和语义。
4. CPU Sampling 与 Wall-clock Sampling 不得混为一谈。
5. 火焰图宽度表达聚合权重，不天然代表执行次数或时间。
6. 栈帧身份必须能够关联完整的方法身份或 Native 符号身份。
7. 虚拟线程与载体线程必须独立建模。
8. 采样误差、丢样、栈截断和符号解析失败必须进入数据质量体系。
9. Profile 差分必须评估环境、负载和采样策略的可比性。
10. 所有跨域关联必须保留来源、时间语义和置信度。

**本规范是后续 CPU Profile 采集适配、分析引擎、火焰图、方法热点分析及跨域性能根因诊断的数据语义基础。**