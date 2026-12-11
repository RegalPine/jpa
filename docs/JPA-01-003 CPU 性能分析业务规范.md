# JPA-01-003 CPU 性能分析业务规范

| 文档属性 | 内容 |
|---|---|
| 文档编号 | JPA-01-003 |
| 文档名称 | CPU 性能分析业务规范 |
| 英文名称 | CPU Performance Analysis Business Specification |
| 所属系列 | JPA-01 业务架构 |
| 关联能力域 | PFM-02 CPU 分析 |
| 版本 | V1.0 |
| 状态 | 初稿 |

---

## 1. 编写目的

### 1.1 编写目标

本规范定义 Java/JVM 性能分析平台的 CPU 性能分析业务能力，建立从 CPU 资源观测、Profile 数据接入、热点识别、调用栈分析到性能问题定位的完整业务体系。

具体目标：

1. 建立 CPU 性能分析的业务概念和指标体系。
2. 区分 CPU 时间、Wall-clock 时间和方法执行时间。
3. 定义 CPU Profile 的业务类型和数据语义。
4. 定义采样数据、调用栈及方法热点分析。
5. 建立火焰图和差分火焰图业务能力。
6. 定义 Java、Native 和 JVM 内部调用路径分析。
7. 建立 CPU 异常识别和诊断证据模型。
8. 明确 CPU 分析与线程、方法、调用链及 GC 分析之间的关系。

### 1.2 业务范围

本规范覆盖：

- CPU 使用分析。
- CPU 时间分析。
- CPU Profile 分析。
- Wall-clock Profile 分析。
- 方法热点分析。
- 类和包级热点分析。
- 调用栈分析。
- 火焰图分析。
- 差分火焰图分析。
- Native 和 JVM 内部调用分析。
- CPU 异常分析。
- Profile 结果对比。

### 1.3 非目标

本规范不定义：

- 操作系统底层 CPU 采样实现。
- JVMTI Agent 具体实现。
- async-profiler 命令行参数细节。
- JFR 二进制解析算法。
- Rust Profile 数据结构和算法实现。
- 方法动态插桩的具体实现。

这些内容由 JPA-03 和 JPA-04 系列规范定义。

---

## 2. 术语与业务概念

| 术语 | 定义 |
|---|---|
| CPU Usage | CPU 资源使用程度 |
| CPU Time | 线程或进程实际消耗的处理器时间 |
| Wall-clock Time | 从时间起点到终点经过的实际时间 |
| Profiling | 通过采样或插桩观察程序执行行为 |
| CPU Profile | 用于描述 CPU 执行活动的性能采样数据 |
| Wall-clock Profile | 用于描述时间区间内程序执行、等待或阻塞活动的采样数据 |
| Sample | 一次性能采样观测 |
| Stack Trace | 某次采样对应的调用栈 |
| Stack Frame | 调用栈中的单个执行帧 |
| Hot Method | 在指定统计口径下占用资源较多的方法 |
| Self Time | 当前方法自身消耗的时间或样本权重 |
| Total Time | 当前方法及其下游调用路径的累计时间或样本权重 |
| Flame Graph | 以调用栈层级和样本权重展示执行分布的图形 |
| Differential Flame Graph | 比较两个 Profile 结果变化的图形 |
| Sampling Rate | 单位时间内采样次数 |
| Profile Session | 一次具有明确目标、时间范围和采样配置的 Profile 活动 |

---

## 3. CPU 性能分析基本原则

### 3.1 CPU 使用率不等于方法执行时间

CPU 使用率描述处理器资源的使用情况。

方法执行时间描述方法执行期间消耗的时间。

两者存在关联，但不是同一个指标。

例如：

- JVM 进程 CPU 使用率较高，可能存在计算密集型方法。
- JVM 进程 CPU 使用率较低，但请求延迟很高，可能存在 I/O 等待或锁等待。
- 某方法 Wall-clock 时间很长，但 CPU 时间很少，可能主要处于等待状态。

因此必须分别展示和分析。

### 3.2 CPU Time 与 Wall-clock Time 分离

平台必须至少区分：

| 类型 | 主要观察对象 | 主要用途 |
|---|---|---|
| Process CPU Time | JVM 进程 | 分析进程处理器时间消耗 |
| Thread CPU Time | JVM 线程 | 分析线程实际处理器时间 |
| CPU Profile | CPU 执行采样 | 定位计算热点 |
| Wall-clock Profile | 时间区间内线程活动 | 识别执行与等待问题 |
| Method Elapsed Time | 方法执行经过时间 | 分析方法延迟 |

不能把 Wall-clock Profile 的样本权重直接解释为 CPU 消耗。

### 3.3 采样结果具有统计属性

采样 Profiling 是对程序执行行为的统计观测。

采样结果受以下因素影响：

- 采样频率。
- 采样持续时间。
- 线程调度。
- 采样机制。
- 样本丢失。
- JVM 运行状态。
- 栈展开完整性。
- JIT 编译和内联。

采样次数不能无条件等同于方法真实调用次数。

### 3.4 采集开销可控

Profile 活动应明确：

- 采样类型。
- 采样频率。
- 采样时长。
- 目标 JVM。
- 目标线程范围。
- 栈深度限制。
- 采集开销预期。
- 资源使用上限。

高频采样和长时间采样必须提供风险提示。

---

## 4. CPU 分析业务能力架构

### 4.1 能力结构

PFM-02 定义八个二级能力。

| 编号 | 二级能力 | 业务职责 |
|---|---|---|
| PFM-02-01 | CPU 使用分析 | 分析 JVM 进程和系统 CPU 使用情况 |
| PFM-02-02 | CPU Profile | 采集结果接入、解析及样本统计 |
| PFM-02-03 | 热点方法分析 | 识别热点方法、类和包 |
| PFM-02-04 | 调用栈分析 | 分析调用路径及栈帧贡献 |
| PFM-02-05 | 火焰图分析 | 构建火焰图和差分火焰图 |
| PFM-02-06 | 执行时间分析 | 分析 CPU 时间和 Wall-clock 时间 |
| PFM-02-07 | 原生代码分析 | 分析 Native 和 JVM 内部调用路径 |
| PFM-02-08 | CPU 异常分析 | 识别 CPU 突增和热点变化 |

### 4.2 业务架构

```mermaid id="cpuarch"
flowchart TB
    A["CPU 性能分析"]

    A --> B["CPU 资源观测"]
    A --> C["Profile 数据分析"]
    A --> D["热点与调用栈"]
    A --> E["火焰图"]
    A --> F["执行时间分析"]
    A --> G["Native 分析"]
    A --> H["CPU 异常诊断"]

    B --> B1["进程 CPU"]
    B --> B2["系统 CPU"]
    B --> B3["线程 CPU"]

    C --> C1["样本解析"]
    C --> C2["样本聚合"]
    C --> C3["采样质量"]

    D --> D1["方法热点"]
    D --> D2["调用路径"]
    D --> D3["栈帧统计"]

    E --> E1["普通火焰图"]
    E --> E2["差分火焰图"]

    F --> F1["CPU Time"]
    F --> F2["Wall-clock Time"]

    H --> I["异常证据"]
```

---

## 5. CPU 使用分析

### 5.1 分析目标

CPU 使用分析负责回答：

- JVM 进程是否消耗过多 CPU？
- CPU 使用是否持续异常？
- CPU 负载来自哪些时间区间？
- 是否存在单核或多核资源竞争？
- CPU 使用变化是否与 GC、线程或请求延迟相关？

### 5.2 指标分类

| 指标 | 业务含义 | 单位 |
|---|---|---|
| Process CPU Usage | JVM 进程 CPU 使用率 | % |
| System CPU Usage | 系统 CPU 使用率 | % |
| Process CPU Time | JVM 进程累计 CPU 时间 | ms/s |
| Thread CPU Time | 线程累计 CPU 时间 | ms/s |
| CPU Core Count | CPU 核心数量 | count |
| CPU Load | CPU 负载指标 | 依来源定义 |
| CPU Throttling | CPU 配额限制导致的节流情况 | 依来源定义 |

### 5.3 CPU 使用率口径

平台必须明确 CPU 使用率的计算口径。

一种常见的多核归一化口径为：

\[
U_{process} =
\frac{\Delta CPUTime}
{\Delta WallTime \times N}
\times 100\%
\]

其中：

- \(\Delta CPUTime\)：进程 CPU 时间增量。
- \(\Delta WallTime\)：实际时间间隔。
- \(N\)：用于归一化的 CPU 核心数量。

若不使用核心数归一化，则可能出现超过 100% 的进程 CPU 使用率。

平台应保留原始值和展示口径，不应将不同口径的数据直接比较。

### 5.4 CPU 分析维度

- JVM 实例维度。
- 进程维度。
- 线程维度。
- 时间窗口维度。
- CPU 核心维度（来源支持时）。
- 容器维度。
- 应用版本维度。

### 5.5 CPU 使用场景

| 场景 | 观察重点 |
|---|---|
| CPU 持续高占用 | 进程 CPU 趋势 |
| CPU 突然升高 | 异常时间窗口 |
| 单线程 CPU 饱和 | 线程 CPU 和调用栈 |
| 容器 CPU 节流 | CPU 配额与节流数据 |
| GC 导致 CPU 增长 | GC 活动与 CPU 关联 |
| 请求吞吐增加 | CPU 消耗与吞吐量关系 |

---

## 6. CPU Profile 业务模型

### 6.1 Profile 定义

CPU Profile 是对 JVM 执行活动进行采样后形成的性能数据集合。

一次 Profile 活动必须具备：

- Profile ID。
- JVM 实例。
- Profile 类型。
- 采样起止时间。
- 采样频率。
- 采集工具。
- 采集配置。
- 样本数量。
- 样本完整性。
- 采集状态。

### 6.2 Profile 类型

| 类型 | 主要观察对象 | 适用场景 |
|---|---|---|
| CPU Sampling | CPU 执行路径 | CPU 热点分析 |
| Wall-clock Sampling | 时间区间内线程栈 | 等待和执行耗时分析 |
| Allocation Sampling | 对象分配活动 | 分配热点分析，主要归属 PFM-03 |
| Lock Sampling | 锁竞争活动 | 锁分析，主要归属 PFM-06 |
| Native Sampling | Native 调用路径 | Native CPU 消耗分析 |

本规范重点负责 CPU Sampling 和 Wall-clock Sampling 的业务语义。

其他 Profile 类型可复用统一 Profile 任务模型，但由相应能力域定义具体业务规则。

### 6.3 Profile 会话

```text
ProfileSession
├── profile_id
├── instance_id
├── profile_type
├── start_time
├── end_time
├── duration
├── sampling_frequency
├── sampling_scope
├── stack_depth
├── collector
├── collector_version
├── sample_count
├── lost_sample_count
├── completeness
├── execution_status
└── metadata
```

### 6.4 Profile 生命周期

```mermaid id="cpulife"
stateDiagram-v2
    [*] --> CREATED
    CREATED --> VALIDATING
    VALIDATING --> READY
    VALIDATING --> FAILED
    READY --> RUNNING
    RUNNING --> STOPPING
    STOPPING --> COMPLETED
    RUNNING --> FAILED
    READY --> CANCELLED
    COMPLETED --> [*]
    FAILED --> [*]
    CANCELLED --> [*]
```

### 6.5 Profile 业务规则

1. 一个 Profile 会话只能关联明确的 JVM 实例及其运行生命周期。
2. Profile 必须记录采集起止时间。
3. Profile 必须记录采样频率及采集工具版本。
4. 采集失败应保留已产生的数据。
5. Profile 结果必须标记是否完整。
6. 采样配置变更必须可追踪。
7. 不同 Profile 类型不得直接合并为相同统计语义。

---

## 7. 样本与调用栈分析

### 7.1 样本定义

样本是某个采样时刻观察到的线程执行状态及其调用栈。

```text
ProfileSample
├── sample_id
├── profile_id
├── event_time
├── thread_identity
├── thread_state
├── sample_weight
├── stack_trace
├── sample_type
├── source
├── completeness
└── metadata
```

### 7.2 调用栈结构

```text
StackTrace
├── stack_trace_id
├── frames[]
│   ├── frame_index
│   ├── class_name
│   ├── method_name
│   ├── method_descriptor
│   ├── source_file
│   ├── line_number
│   ├── frame_type
│   └── code_location
└── stack_metadata
```

### 7.3 栈帧类型

| 类型 | 说明 |
|---|---|
| JAVA | Java 方法栈帧 |
| NATIVE | Native 方法栈帧 |
| JVM_INTERNAL | JVM 内部执行栈帧 |
| KERNEL | 内核调用栈帧 |
| UNKNOWN | 无法识别的栈帧 |

### 7.4 调用栈分析

支持：

- 调用路径聚合。
- 栈帧统计。
- 方法热点统计。
- 调用者与被调用者分析。
- 栈深度分析。
- 线程维度分析。
- Java 与 Native 栈关联。

### 7.5 调用栈完整性

采样结果可能存在：

- 栈展开失败。
- 部分栈帧缺失。
- JIT 内联造成的方法边界缺失。
- Native 栈不可解析。
- 符号信息缺失。
- 样本丢失。

平台必须保留完整性状态，不得将不完整栈伪装为完整调用路径。

---

## 8. 热点方法分析

### 8.1 热点定义

热点方法是指在指定统计范围和统计口径下，贡献较高的资源消耗或采样权重的方法。

热点不等于性能缺陷。

高频方法可能是正常业务主路径，也可能是低成本方法的大量调用。

### 8.2 热点分类

| 热点类型 | 说明 |
|---|---|
| CPU Hot Method | CPU 样本权重较高的方法 |
| Wall-clock Hot Method | Wall-clock 样本权重较高的方法 |
| Self Hot Method | 自身时间贡献较高的方法 |
| Total Hot Method | 包含下游调用的累计时间贡献较高的方法 |
| Thread Hot Method | 特定线程中的热点方法 |
| Native Hot Method | Native 调用路径中的热点方法 |

### 8.3 热点统计

设方法 \(m\) 的样本权重为 \(W_m\)，全部样本权重为 \(W_{total}\)。

方法样本占比：

\[
P_m = \frac{W_m}{W_{total}}\times100\%
\]

该占比是采样统计结果，不应直接描述为方法的精确 CPU 使用率。

### 8.4 Self 与 Total 统计

- Self：只统计当前方法所在栈帧的权重。
- Total：统计当前方法及其下游调用路径的权重。

必须在 UI、CLI 和报告中保持统一语义。

### 8.5 热点分析维度

- 方法。
- 类。
- 包。
- 线程。
- 调用路径。
- 时间区间。
- Profile 会话。
- Java/Native 类型。

### 8.6 热点排序

支持：

- 样本权重排序。
- Self 权重排序。
- Total 权重排序。
- 样本占比排序。
- 时间变化排序。
- 线程贡献排序。

---

## 9. 火焰图分析

### 9.1 业务目标

火焰图用于展示采样数据中的调用栈分布及各调用路径的相对权重。

### 9.2 火焰图结构

火焰图应表达：

- 横向宽度：对应样本权重。
- 纵向层级：调用栈深度。
- 每个矩形：一个聚合后的调用栈节点。
- 节点关系：调用路径的父子关系。

### 9.3 火焰图类型

| 类型 | 用途 |
|---|---|
| CPU Flame Graph | 分析 CPU 执行热点 |
| Wall-clock Flame Graph | 分析时间区间内的线程活动 |
| Differential Flame Graph | 对比两个 Profile 的变化 |
| Thread Flame Graph | 分析特定线程执行路径 |
| Native Flame Graph | 分析 Native 调用路径 |

### 9.4 火焰图交互能力

支持：

1. 点击节点展开调用路径。
2. 展示方法和类信息。
3. 查看 Self 与 Total 权重。
4. 根据方法名搜索。
5. 按包名过滤。
6. 按线程过滤。
7. 按栈帧类型过滤。
8. 定位原始调用栈。
9. 对选中调用路径生成分析摘要。
10. 导出 SVG 或其他支持格式。

### 9.5 火焰图业务规则

1. 同一火焰图内所有节点必须使用一致的样本权重口径。
2. 不同 Profile 类型不能直接使用同一标题和统计解释。
3. 采样窗口不同的 Profile 应明确标注时间范围。
4. 不完整调用栈必须保留完整性标记。
5. 火焰图宽度不应被解释为精确方法执行次数。
6. 搜索和过滤不得改变原始 Profile 数据。

---

## 10. 差分火焰图与性能对比

### 10.1 分析目标

差分分析用于比较两个 Profile 结果之间的热点变化。

典型用途：

- 代码修改前后性能对比。
- JVM 参数调整前后对比。
- 应用版本升级前后对比。
- 高负载和低负载场景对比。
- 异常时间段和正常时间段对比。

### 10.2 对比条件

两个 Profile 至少需要比较：

- JVM 实例或等价运行环境。
- 应用版本。
- JVM 版本。
- 采样类型。
- 采样频率。
- 采样持续时间。
- 采样负载。
- 线程范围。
- 样本完整性。

如果环境或负载不同，必须标记对比限制。

### 10.3 差分指标

对方法 \(m\)，定义两个 Profile 的归一化样本占比：

\[
P_A(m)=\frac{W_A(m)}{W_A(total)}
\]

\[
P_B(m)=\frac{W_B(m)}{W_B(total)}
\]

占比变化：

\[
\Delta P(m)=P_B(m)-P_A(m)
\]

平台应同时支持绝对样本权重变化和归一化占比变化。

### 10.4 对比结果分类

| 类型 | 含义 |
|---|---|
| INCREASED | 样本占比增加 |
| DECREASED | 样本占比下降 |
| NEW | 新出现的热点路径 |
| DISAPPEARED | 原有热点路径消失 |
| UNCHANGED | 变化不明显 |
| INCOMPARABLE | 数据条件不满足比较要求 |

### 10.5 差分分析限制

1. 采样总量不同不代表性能必然变差。
2. 样本占比变化不代表绝对 CPU 时间变化。
3. 两个 Profile 的负载差异可能造成热点变化。
4. 方法内联、符号变化可能影响调用路径匹配。
5. 差分结果必须保留原始 Profile 引用。

---

## 11. 执行时间分析

### 11.1 CPU 时间分析

CPU 时间表示线程或进程实际消耗的处理器时间。

主要用途：

- 分析计算密集型方法。
- 识别 CPU 消耗较高的线程。
- 分析线程之间的 CPU 资源分布。
- 判断热点方法对 CPU 的贡献。

### 11.2 Wall-clock 时间分析

Wall-clock 时间表示实际经过的时间。

它可能包含：

- CPU 执行时间。
- 锁等待。
- I/O 等待。
- 线程调度等待。
- 其他阻塞和暂停时间。

因此 Wall-clock Profile 不能直接作为 CPU Profile 使用。

### 11.3 时间分析模型

| 分析对象 | 统计指标 |
|---|---|
| JVM 进程 | CPU Time、CPU Usage |
| 线程 | Thread CPU Time、Wall-clock Activity |
| 方法 | Self、Total、Elapsed Time |
| 调用路径 | 累计样本权重、调用路径占比 |
| Profile | 采样窗口、样本数量、采样权重 |

### 11.4 时间口径业务规则

1. 时间单位必须统一并明确。
2. CPU Time 和 Wall-clock Time 必须独立展示。
3. 线程等待时间不能计入 CPU 时间。
4. 方法包含时间不能简单累加所有调用层级。
5. 不同采样机制产生的时间估计值必须标注来源。
6. 不能将采样权重直接称为精确耗时。

---

## 12. Native 与 JVM 内部分析

### 12.1 分析范围

CPU 分析不仅关注 Java 方法，还应支持：

- JNI 方法。
- Native Library。
- JVM 内部函数。
- JIT 编译代码。
- 操作系统调用。
- 内核调用栈（数据源支持时）。

### 12.2 Native 符号识别

支持：

- 符号名称。
- 动态库名称。
- 模块地址。
- 调用地址。
- 符号解析状态。
- 模块版本信息。

### 12.3 JVM 内部栈帧

应能够识别和分类：

- GC 相关执行路径。
- JIT 编译线程。
- JVM 内部运行线程。
- VM 操作相关调用。
- Safepoint 相关活动。

深度 JVM 内部机制解释由 PFM-09 负责。

### 12.4 符号缺失处理

符号无法解析时，应保留：

- 原始地址。
- 模块信息。
- 符号状态。
- 解析失败原因。

不得丢弃未知栈帧。

---

## 13. CPU 异常分析

### 13.1 异常类型

| 异常类型 | 识别目标 |
|---|---|
| CPU_SPIKE | CPU 突增 |
| CPU_SUSTAINED_HIGH | CPU 持续高占用 |
| HOT_METHOD_CHANGE | 热点方法变化 |
| THREAD_CPU_IMBALANCE | 线程 CPU 分布不均 |
| NATIVE_CPU_HIGH | Native CPU 占用异常 |
| JVM_INTERNAL_CPU_HIGH | JVM 内部 CPU 消耗异常 |
| PROFILE_REGRESSION | Profile 对比出现性能退化 |
| CPU_THROTTLING | CPU 配额节流 |

### 13.2 异常分析流程

```mermaid id="cpuanomaly"
flowchart TD
    A["发现 CPU 指标异常"]
    B["确定异常时间窗口"]
    C["检查 JVM 运行环境"]
    D["获取 CPU Profile"]
    E["分析热点方法"]
    F["分析调用栈"]
    G["关联线程和调用链"]
    H["形成根因候选"]
    I["组织诊断证据"]
    J["输出诊断报告"]

    A --> B --> C --> D --> E --> F
    F --> G --> H --> I --> J
```

### 13.3 典型诊断场景

#### 场景一：CPU 持续高占用

分析步骤：

1. 查询 PFM-01 的 CPU 使用率。
2. 确定异常时间范围。
3. 获取 CPU Profile。
4. 识别热点方法和调用路径。
5. 判断热点来自 Java、Native 还是 JVM 内部代码。
6. 检查线程分布。
7. 关联 GC 和请求调用链。
8. 形成诊断证据。

#### 场景二：CPU 使用率低但请求延迟高

分析步骤：

1. 检查进程 CPU 使用情况。
2. 获取 Wall-clock Profile。
3. 识别等待和阻塞路径。
4. 关联 PFM-05 线程分析。
5. 关联 PFM-06 锁分析。
6. 关联 PFM-08 调用链。
7. 判断是否存在等待型瓶颈。

#### 场景三：升级后 CPU 消耗增加

分析步骤：

1. 获取升级前 Profile。
2. 获取升级后 Profile。
3. 校验运行环境和负载条件。
4. 生成差分火焰图。
5. 定位新增或增长的热点路径。
6. 关联版本变更。
7. 输出性能回归候选。

### 13.4 根因结论约束

CPU 异常不必然意味着 CPU Profile 中最高的热点方法就是根因。

诊断结论应考虑：

- 资源消耗是否实际增加。
- 调用路径是否与异常相关。
- 业务负载是否发生变化。
- 是否存在 GC 或线程调度影响。
- 是否存在 Native 或系统级瓶颈。
- 证据是否足以支持因果解释。

---

## 14. CPU 分析报告

### 14.1 报告结构

```text
CpuAnalysisReport
├── report_id
├── profile_id
├── instance_id
├── environment
├── analysis_window
├── profile_type
├── sampling_configuration
├── sample_quality
├── cpu_summary
├── hot_methods
├── hot_classes
├── hot_packages
├── hot_threads
├── stack_analysis
├── flame_graph_reference
├── native_analysis
├── anomaly_findings
├── evidence_references
└── limitations
```

### 14.2 报告内容

报告至少包括：

1. 分析摘要。
2. JVM 运行环境。
3. Profile 采样信息。
4. CPU 使用情况。
5. 热点方法排行。
6. 热点调用路径。
7. 火焰图。
8. Java/Native 消耗分布。
9. 异常识别结果。
10. 诊断证据。
11. 进一步分析建议。
12. 分析限制。

---

## 15. 产品形态映射

### 15.1 Desktop

支持：

- CPU 监控趋势。
- Profile 会话管理。
- 火焰图交互。
- 热点方法浏览。
- 调用栈探索。
- 差分火焰图。
- 多线程 CPU 分布。
- CPU 分析报告。

### 15.2 CLI

建议业务命令：

```bash
# 查询 CPU 指标
jpa cpu metrics --instance <instance-id>

# 创建 CPU Profile
jpa cpu profile start --instance <instance-id>

# 停止 Profile
jpa cpu profile stop --profile <profile-id>

# 分析 Profile
jpa cpu analyze <profile-file>

# 查看热点方法
jpa cpu hotspots <profile-file>

# 生成火焰图
jpa cpu flamegraph <profile-file> --output flamegraph.svg

# 对比两个 Profile
jpa cpu diff <baseline> <candidate>

# 生成分析报告
jpa cpu report <profile-file> --format markdown
```

以上为业务命令示意，最终命令结构由 JPA-06-002 定义。

### 15.3 Agent Skill

支持：

- 识别 CPU 高占用问题。
- 规划 Profile 采集任务。
- 选择 CPU 或 Wall-clock 分析方式。
- 调用热点分析。
- 解释火焰图结果。
- 关联线程和调用链。
- 生成诊断报告。

Agent 必须区分只读分析与主动采集操作，并遵守采集授权约束。

---

## 16. 业务安全与采集开销

### 16.1 风险分级

| 操作 | 风险级别 | 约束 |
|---|---|---|
| 查看历史 Profile | LOW | 只读 |
| 分析离线 Profile | LOW | 控制本地资源 |
| 查询 CPU 指标 | LOW | 监控权限 |
| 短期 CPU Profiling | MEDIUM | 采集授权和开销提示 |
| 高频 CPU Profiling | HIGH | 明确授权和资源限制 |
| 长时间 Profile | HIGH | 限制持续时间和数据规模 |
| 动态插桩 | HIGH | 由运行时诊断规范控制 |

### 16.2 采集限制

必须支持：

- 采样频率限制。
- 最大采集持续时间。
- 最大样本数量。
- 最大数据文件大小。
- 单 JVM 并发 Profile 限制。
- 采集失败保护。
- 用户主动停止。

### 16.3 数据安全

Profile 数据可能包含：

- 类名和方法名。
- 包结构。
- 业务代码调用路径。
- 线程名称。
- Native 模块信息。

导出和共享时应考虑代码结构及业务信息泄露风险。

---

## 17. 业务验收标准

### 17.1 Profile 管理

- 支持 Profile 会话创建和管理。
- 支持 CPU 与 Wall-clock Profile 区分。
- 记录采样配置和采集来源。
- 记录采样时间和数据完整性。
- 支持离线 Profile 导入。

### 17.2 调用栈分析

- 支持 Java 栈帧解析。
- 支持 Native 栈帧识别。
- 支持方法和类级聚合。
- 支持 Self 和 Total 统计。
- 保留未知栈帧和不完整栈信息。

### 17.3 火焰图

- 支持 CPU 火焰图。
- 支持 Wall-clock 火焰图。
- 支持调用路径搜索。
- 支持栈帧过滤。
- 支持差分火焰图。
- 支持图形导出。

### 17.4 分析准确性

- 不将采样次数当作精确调用次数。
- 不将 Wall-clock 样本当作 CPU 时间。
- 不将热点方法直接判定为性能缺陷。
- 不忽略采样频率和采样完整性。
- 不将不同统计口径的 Profile 直接比较。

### 17.5 安全性

- 在线采集具备授权检查。
- Profile 具备资源限制。
- 支持主动停止。
- 采集任务保留执行记录。
- 失败采集能够保留已有有效数据。

---

## 18. 与其他规范的关系

| 文档编号 | 文档名称 | 关系 |
|---|---|---|
| JPA-01-001 | 业务能力架构规范 | 上位业务能力定义 |
| JPA-01-002 | JVM 性能监控业务规范 | 提供 CPU 指标和运行上下文 |
| JPA-01-004 | 内存分析业务规范 | 共享 Profile 采集及分析模型 |
| JPA-01-005 | GC 分析业务规范 | 提供 GC 对 CPU 的影响分析 |
| JPA-01-006 | 线程与锁分析业务规范 | 提供线程和锁关联分析 |
| JPA-01-007 | 方法性能分析业务规范 | 提供方法级性能语义 |
| JPA-01-008 | 调用链分析业务规范 | 提供请求链路关联 |
| JPA-01-009 | JVM 内部运行分析业务规范 | 深化 JVM 内部热点分析 |
| JPA-01-011 | 性能根因分析业务规范 | 综合 CPU 分析证据 |
| JPA-03-006 | CPU Profiler 集成规范 | 定义 Profiler 工具接入 |
| JPA-04-002 | CPU Profile 分析规范 | 定义 Profile 解析和分析引擎 |
| JPA-04-003 | 火焰图分析规范 | 定义火焰图构建和展示数据 |
| JPA-07-004 | 解析器技术规范 | 定义底层数据解析实现 |

---

## 19. 结论

JPA-01-003 建立了 CPU 性能分析业务体系。

平台必须将 CPU 资源观测、CPU Profiling、Wall-clock Profiling、方法热点、调用栈和火焰图作为相互关联但语义独立的分析能力。

CPU 分析的核心价值不是简单展示 CPU 使用率，而是通过采样和调用路径识别实际资源消耗位置，并与线程、方法、GC 和调用链等专业分析能力协作，形成可追溯的性能证据。

**下一份规范：JPA-01-004《内存分析业务规范》。**