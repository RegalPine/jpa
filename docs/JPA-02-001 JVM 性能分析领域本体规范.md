# JPA-02-001 JVM 性能分析领域本体规范

| 文档属性 | 内容 |
|---|---|
| 文档编号 | JPA-02-001 |
| 文档名称 | JVM 性能分析领域本体规范 |
| 规范系列 | JPA-02 领域本体与数据模型 |
| 版本 | V1.0 初稿 |
| 状态 | 初稿 |
| 适用产品 | Java Performance Intelligence Platform |
| 前置规范 | JPA-00、JPA-01 |
| 后续规范 | JPA-02-002 ～ JPA-02-012 |

---

## 1. 编写目的

本规范定义 Java 性能分析平台的顶层领域本体（Domain Ontology），建立统一的领域概念体系、实体分类、关系语义、标识规则和一致性约束。

核心目标：

1. 建立统一的 JVM 性能分析领域概念体系。
2. 明确分析对象、运行环境、数据资产、分析任务和诊断结果之间的关系。
3. 统一不同数据采集源的领域语义。
4. 为 CPU、内存、GC、线程、锁、方法、调用链等专业领域提供基础本体。
5. 为 Rust 核心引擎、SQLite 持久化和分析数据文件建立一致的语义基础。
6. 支持在线分析、离线分析以及多源关联分析。
7. 保证分析结果能够追溯至原始数据和实际运行对象。

本规范定义的是领域语义，不直接规定数据库表结构、Rust Struct、序列化协议或物理存储格式。

## 2. 本体设计原则

### 2.1 统一语义原则

同一个领域概念不能因为数据来自 JMX、JFR、HPROF、GC Log 或 OpenTelemetry 而产生不同的业务定义。

不同来源可以具有不同的数据结构和观测能力，但进入统一领域模型后必须明确其语义映射。

### 2.2 事实与推断分离原则

领域模型必须区分：

- 原始观测事实（Observation）。
- 标准化事实（Normalized Fact）。
- 分析发现（Finding）。
- 推断（Inference）。
- 假设（Hypothesis）。
- 诊断结论（Conclusion）。
- 建议（Recommendation）。

推断不能覆盖原始事实。

### 2.3 对象身份与观测身份分离原则

同一个 JVM 实例在不同时间、不同采集会话中可以产生多份观测数据。

领域模型必须区分：

- 被观测对象的身份。
- 观测事件的身份。
- 数据采集任务的身份。
- 数据资产的身份。
- 分析结果的身份。

### 2.4 时间语义独立原则

领域实体的创建时间、发生时间、采集时间、处理时间和分析时间具有不同语义。

不得统一简化为单一时间字段。

### 2.5 来源可追溯原则

所有关键观测和派生分析结果必须能够追溯数据来源、采集方式、处理过程及相关版本。

### 2.6 可扩展原则

领域模型应支持：

- 不同 JDK 版本。
- 不同 JVM 实现。
- 不同操作系统。
- 容器与虚拟化环境。
- 平台线程和虚拟线程。
- JVM 内部事件与 Native 运行时事件。
- 新型采集协议和分析算法。

## 3. 领域本体总体架构

### 3.1 顶层领域划分

JVM 性能分析领域划分为以下十个本体模块：

| 编号 | 本体模块 | 核心内容 |
|---|---|---|
| DOM-01 | 运行主体本体 | JVM、应用、进程、主机、容器 |
| DOM-02 | 运行环境本体 | JDK、JVM 实现、操作系统、运行配置 |
| DOM-03 | 性能观测本体 | 指标、事件、采样、快照 |
| DOM-04 | 性能数据本体 | 原始数据、标准化数据、数据资产 |
| DOM-05 | 性能分析本体 | 分析任务、分析结果、统计对象 |
| DOM-06 | 性能执行本体 | 线程、方法、类、锁、对象 |
| DOM-07 | 调用关系本体 | 方法调用、Trace、Span、执行上下文 |
| DOM-08 | 诊断本体 | Finding、Hypothesis、Evidence、Conclusion |
| DOM-09 | 时间与关联本体 | 时间窗口、时钟、关联关系 |
| DOM-10 | 管理与治理本体 | 会话、任务、权限、审计、版本 |

以上模块是顶层语义分类，不代表必须采用相同数量的代码模块或数据库表。

### 3.2 顶层本体关系

```mermaid
flowchart TD
    ENV[运行环境 Environment]
    APP[应用 Application]
    JVM[JVM 实例 JVM Instance]
    OBS[性能观测 Observation]
    DATA[性能数据 Data Asset]
    ANALYSIS[分析任务 Analysis]
    RESULT[分析结果 Analysis Result]
    DIAG[诊断对象 Diagnosis]
    EVIDENCE[证据 Evidence]
    TIME[时间语义 Temporal]
    SESSION[会话 Session]

    ENV --> JVM
    APP --> JVM
    JVM --> OBS
    OBS --> DATA
    DATA --> ANALYSIS
    ANALYSIS --> RESULT
    RESULT --> DIAG
    DIAG --> EVIDENCE
    OBS --> TIME
    DATA --> TIME
    ANALYSIS --> SESSION
```

### 3.3 核心概念层次

```text
Java Performance Domain
│
├── Runtime Domain
│   ├── Application
│   ├── JVM Instance
│   ├── Process
│   ├── Host
│   ├── Container
│   └── Runtime Environment
│
├── Observation Domain
│   ├── Metric
│   ├── Event
│   ├── Sample
│   ├── Snapshot
│   └── Observation
│
├── Performance Domain
│   ├── CPU
│   ├── Memory
│   ├── GC
│   ├── Thread
│   ├── Lock
│   ├── Class
│   ├── Method
│   └── Trace
│
├── Analysis Domain
│   ├── Analysis Task
│   ├── Analysis Result
│   ├── Finding
│   └── Baseline
│
├── Diagnosis Domain
│   ├── Hypothesis
│   ├── Evidence
│   ├── Conclusion
│   ├── Recommendation
│   └── Verification
│
└── Governance Domain
    ├── Session
    ├── Data Asset
    ├── Permission
    ├── Audit
    └── Version
```

## 4. 顶层本体概念定义

### 4.1 Runtime Entity

运行主体，表示被观测的 Java 应用及其运行实例。

包括：

- Application
- JVM Instance
- Process
- Host
- Container
- Runtime Environment

### 4.2 Observation Entity

性能观测实体，表示从运行主体或外部系统获得的可观测事实。

包括：

- Metric Observation
- Event Observation
- Sample Observation
- Snapshot Observation
- Trace Observation

Observation 必须能够表达观测来源、时间范围、目标对象和观测方式。

### 4.3 Data Entity

数据实体，表示平台管理的原始数据、标准化数据和派生数据。

包括：

- Raw Data
- Normalized Data
- Derived Data
- Data Asset
- Data Segment

### 4.4 Analysis Entity

分析实体，表示平台对性能数据执行分析后形成的业务对象。

包括：

- Analysis Task
- Analysis Execution
- Analysis Result
- Analysis Finding
- Performance Baseline

### 4.5 Diagnostic Entity

诊断实体，表示对性能问题进行分析和判断形成的对象。

包括：

- Diagnostic Session
- Hypothesis
- Evidence
- Finding
- Conclusion
- Recommendation
- Verification Step

### 4.6 Governance Entity

管理与治理实体，表示平台对任务、权限、数据和审计的管理对象。

包括：

- User
- Agent Session
- Analysis Session
- Task
- Permission
- Approval
- Audit Record
- Version

## 5. 核心实体分类

### 5.1 实体分类原则

实体必须满足以下至少一项：

1. 具有独立业务身份。
2. 具有独立生命周期。
3. 需要被单独引用。
4. 需要建立稳定关系。
5. 需要进行独立管理或审计。

纯粹的计算中间变量不一定需要定义为领域实体。

### 5.2 核心实体清单

| 实体 | 中文名称 | 说明 |
|---|---|---|
| Application | 应用 | 被分析的应用系统 |
| JVMInstance | JVM 实例 | 一次 JVM 运行实例 |
| Process | 进程 | 操作系统进程 |
| Host | 主机 | 运行 JVM 的主机 |
| Container | 容器 | JVM 所在容器 |
| RuntimeEnvironment | 运行环境 | JVM 和系统运行环境 |
| Observation | 观测 | 一次或一组观测事实 |
| Metric | 指标定义 | 性能指标的语义定义 |
| MetricSample | 指标样本 | 指标在某个时间点或区间的值 |
| Event | 事件 | 发生于特定时间的运行时事件 |
| Profile | 性能剖析数据 | CPU、Wall-clock 等剖析数据 |
| Snapshot | 快照 | 某个时间点的运行状态 |
| DataAsset | 数据资产 | 平台管理的数据对象 |
| AnalysisTask | 分析任务 | 一次分析工作 |
| AnalysisResult | 分析结果 | 分析任务产生的结果 |
| Finding | 分析发现 | 从数据中识别的事实或异常 |
| Hypothesis | 假设 | 待验证的解释 |
| Evidence | 证据 | 支持或反驳假设的材料 |
| Conclusion | 诊断结论 | 经证据支持的判断 |
| Recommendation | 建议 | 优化或处置建议 |
| Session | 会话 | 一组相关交互或分析活动 |

专业领域实体将在后续 JPA-02 规范中进一步定义。

## 6. 核心实体关系

### 6.1 Application 与 JVMInstance

一个 Application 可以对应多个 JVMInstance。

一个 JVMInstance 在运行生命周期内归属于一个主要 Application，但可能同时承载多个逻辑组件。

关系定义：

| 属性 | 定义 |
|---|---|
| Domain | Application |
| Range | JVMInstance |
| 关系 | operatesAs / runs |
| 基数 | 1:N |
| 约束 | JVMInstance 必须能够确定其主要应用归属，未知时允许暂缺 |

### 6.2 JVMInstance 与 Process

一个 JVMInstance 通常对应一个操作系统进程。

但进程标识可能在 JVM 退出后被复用，因此不能单独以 PID 作为 JVMInstance 的永久身份。

关系：

- JVMInstance runsIn Process。
- Process hosts JVMInstance。

### 6.3 JVMInstance 与 RuntimeEnvironment

一个 JVMInstance 在其运行生命周期中关联一个运行环境描述。

环境配置可能随采集时间、容器限制或外部配置发生变化，因此应区分：

- 启动环境。
- 当前环境快照。
- 历史环境变化。

### 6.4 JVMInstance 与 Observation

一个 JVMInstance 可以产生多条 Observation。

Observation 必须关联：

- 目标 JVM。
- 观测时间。
- 观测来源。
- 采集会话或数据资产。
- 观测语义。

### 6.5 Observation 与 DataAsset

Observation 可以由一个或多个 DataAsset 支持。

一个 DataAsset 也可以包含多个 Observation。

例如，一份 JFR 文件可以包含大量事件和样本。

### 6.6 DataAsset 与 AnalysisTask

一个 AnalysisTask 可以消费多个 DataAsset。

一个 DataAsset 可以被多个 AnalysisTask 重复分析。

分析任务必须保留输入数据引用及版本信息。

### 6.7 AnalysisTask 与 AnalysisResult

一个 AnalysisTask 可以产生一个或多个 AnalysisResult。

AnalysisResult 必须关联产生它的 AnalysisTask，并记录分析算法和版本。

### 6.8 AnalysisResult 与 Diagnostic Entity

分析结果可以形成 Finding，也可以成为 Hypothesis 的证据。

分析结果本身不必然是诊断结论。

## 7. 关系模型

### 7.1 关系类型

平台定义以下基础关系类型：

| 关系类型 | 含义 | 示例 |
|---|---|---|
| belongsTo | 归属 | JVM 属于应用 |
| runsIn | 运行于 | JVM 运行于进程 |
| hostedOn | 承载于 | 进程运行于主机 |
| observes | 观测 | Observation 观测 JVM |
| generatedBy | 由……生成 | DataAsset 由采集任务生成 |
| derivedFrom | 派生自 | 派生数据来源于原始数据 |
| consumes | 消费 | AnalysisTask 消费 DataAsset |
| produces | 产生 | AnalysisTask 产生 AnalysisResult |
| references | 引用 | Finding 引用 Evidence |
| supports | 支持 | Evidence 支持 Hypothesis |
| contradicts | 反驳 | Evidence 反驳 Hypothesis |
| verifies | 验证 | AnalysisResult 验证 Hypothesis |
| relatedTo | 关联 | 两个事件存在关联 |
| occursDuring | 发生于 | Event 发生于时间窗口 |
| executedIn | 执行于 | Method 执行于 JVM |
| calls | 调用 | Method 调用 Method |

### 7.2 关系定义要求

每条重要关系必须定义：

- 关系名称。
- Domain。
- Range。
- 基数。
- 方向。
- 是否允许反向关系。
- 是否具有时间属性。
- 是否具有来源信息。
- 是否具有置信度。
- 是否允许关系未知。

### 7.3 关系与属性的区分

具有独立身份、生命周期或可追溯要求的概念应建模为实体，而不是简单字段。

例如：

- 一次采集任务应为实体，而非仅保存采集时间。
- 一次分析执行应为实体，而非仅保存分析状态。
- 一个诊断假设应为实体，而非仅保存文本。
- 一条证据关系应支持引用和追溯，而非仅保存布尔值。

## 8. 领域身份与标识体系

### 8.1 标识原则

领域实体的身份必须独立于其展示名称和物理存储位置。

禁止将以下值单独作为全局唯一领域标识：

- PID。
- 线程名称。
- 线程 ID。
- 类名。
- 方法名。
- 文件路径。
- 时间戳。
- Trace ID（脱离其来源和语义时）。

### 8.2 标识分类

| 标识 | 说明 |
|---|---|
| Entity ID | 平台领域实体标识 |
| Source ID | 外部来源中的标识 |
| Natural Key | 业务自然键 |
| Runtime ID | JVM 或运行时内部标识 |
| Asset ID | 数据资产标识 |
| Task ID | 任务标识 |
| Execution ID | 执行实例标识 |

### 8.3 JVMInstance 身份

JVMInstance 应由平台生成稳定 Entity ID。

其身份上下文至少考虑：

- JVM 启动实例。
- 进程身份。
- 主机或容器身份。
- JVM 启动时间。
- 采集来源。
- JVM 运行时标识。

同一 PID 被复用时，必须创建新的 JVMInstance。

### 8.4 专业对象标识

以下对象必须在专业本体中定义复合身份：

- Thread：目标 JVM、线程身份及生命周期。
- Class：目标 JVM、ClassLoader 和类身份。
- Method：类身份、方法名称、描述符及版本上下文。
- Object：Heap Dump 或对象采集范围内的对象身份。
- Span：Trace 上下文和 Span 标识。
- Event：来源、目标、时间和来源事件标识。

## 9. 观测事实与数据语义

### 9.1 Observation 定义

Observation 表示平台获得的一项可追溯观测事实。

其核心属性：

| 属性 | 说明 |
|---|---|
| observationId | 观测标识 |
| subjectId | 被观测对象 |
| observationType | 观测类型 |
| source | 数据来源 |
| observedAt | 观测时间 |
| timeRange | 观测时间范围 |
| value | 观测值或内容引用 |
| quality | 数据质量 |
| provenance | 数据来源和处理信息 |

### 9.2 观测类型

- Metric Observation。
- Event Observation。
- Sample Observation。
- Snapshot Observation。
- Trace Observation。
- State Observation。

### 9.3 事实不可变性

原始观测事实不得因后续分析结果而被覆盖。

如果发生纠错，应通过新版本、修正记录或派生对象表达，并保留原始记录。

### 9.4 缺失与未知

以下状态必须明确区分：

- 已观测到值。
- 未采集。
- 不支持采集。
- 采集失败。
- 数据损坏。
- 不适用。
- 未知。

不得将缺失值自动解释为零。

## 10. 数据资产本体

### 10.1 DataAsset 定义

DataAsset 是平台可独立管理、引用、分析和追溯的数据资源。

示例：

- JFR 文件。
- HPROF 文件。
- GC Log。
- Thread Dump。
- CPU Profile。
- OTLP Trace 数据。
- 性能测试结果。
- 标准化事件数据。

### 10.2 数据资产属性

| 属性 | 说明 |
|---|---|
| assetId | 数据资产标识 |
| assetType | 数据资产类型 |
| source | 来源 |
| target | 关联运行主体 |
| createdAt | 生成时间 |
| acquiredAt | 获取时间 |
| timeRange | 数据覆盖时间 |
| format | 数据格式 |
| size | 数据大小 |
| integrity | 完整性信息 |
| version | 资产版本 |
| storageRef | 存储引用 |
| retentionPolicy | 保留策略 |

### 10.3 原始数据与派生数据

必须区分：

1. Raw Data：原始采集数据。
2. Normalized Data：经过语义标准化的数据。
3. Derived Data：通过分析计算形成的数据。
4. Report Data：面向展示或报告的数据。

不同层次的数据不得混淆。

## 11. 分析与诊断对象本体

### 11.1 分析对象

AnalysisTask 表示一个独立的分析业务任务。

AnalysisResult 表示该任务产生的结果。

二者必须分离，以支持：

- 一个任务多次执行。
- 一个任务产生多个结果。
- 分析算法版本变化。
- 相同数据使用不同参数分析。
- 分析任务重试和失败恢复。

### 11.2 Finding 与 Conclusion

Finding 表示从数据中发现的事实或异常。

Conclusion 表示经过分析和证据评估后形成的诊断判断。

例如：

- Finding：某时间窗口内 GC 暂停时间显著增加。
- Hypothesis：GC 压力是响应时间上升的主要原因。
- Evidence：GC 事件、请求延迟和时间关联分析结果。
- Conclusion：当前证据支持 GC 暂停对该时间段延迟增加有明显贡献。

Finding 不应自动升级为 Conclusion。

### 11.3 Evidence

Evidence 是诊断推理中的独立引用对象。

证据可以来自：

- 原始事件。
- 指标样本。
- Profile 样本。
- 对象图分析结果。
- Trace。
- Thread Dump。
- 分析引擎输出。
- 人工确认的信息。

证据应支持正向、反向或中性关系。

## 12. 时间本体基础定义

### 12.1 时间属性分类

| 属性 | 含义 |
|---|---|
| occurredAt | 事件实际发生时间 |
| observedAt | 观测时间 |
| collectedAt | 采集时间 |
| receivedAt | 数据接收时间 |
| processedAt | 数据处理时间 |
| analyzedAt | 分析时间 |
| createdAt | 领域对象创建时间 |

### 12.2 时间窗口

时间窗口必须明确：

- 起始时间。
- 结束时间。
- 边界是否包含。
- 时区或时间基准。
- 时间精度。
- 时钟来源。
- 是否存在时间不确定性。

### 12.3 时间关系

平台至少支持：

- before。
- after。
- overlaps。
- contains。
- startsAt。
- endsAt。
- occursDuring。

复杂的跨数据源时间关联由 JPA-02-011 进一步定义。

## 13. 来源与数据溯源本体

### 13.1 Provenance

Provenance 表示某个事实或数据对象的来源与生成过程。

至少记录：

- Source Type。
- Source ID。
- Collector。
- Collector Version。
- Acquisition Method。
- Processing Pipeline。
- Transformation Version。
- Original Asset。
- Acquisition Time。

### 13.2 来源类型

| 来源 | 示例 |
|---|---|
| JVM Native | JFR、JMX |
| JVM Agent | JVMTI、Java Agent |
| External Profiler | async-profiler |
| Runtime Log | GC Log |
| Application Telemetry | OpenTelemetry |
| Platform Analysis | 内部分析引擎 |
| User Input | 用户提供的信息 |
| Imported Asset | 外部导入文件 |

### 13.3 溯源约束

派生数据必须能够追溯到其输入数据及转换过程。

如果无法确定来源，应明确标记为来源未知，不得虚构来源。

## 14. 领域一致性约束

### 14.1 身份一致性

- JVMInstance 的身份不得仅由 PID 决定。
- 线程、类和方法身份必须考虑所属 JVM。
- 外部标识必须保留来源命名空间。
- 同名实体不能自动视为同一实体。

### 14.2 时间一致性

- 事件时间与采集时间必须分离。
- 时间窗口必须明确边界。
- 不同时间基准不得未经转换直接比较。
- 时间关联必须保留精度和误差。

### 14.3 数据一致性

- 原始事实不可被分析结果覆盖。
- 缺失数据不得默认为零。
- 数据资产必须具有来源和完整性描述。
- 派生结果必须保留算法和版本信息。

### 14.4 诊断一致性

- Finding 不等于 Conclusion。
- Evidence 必须能够追溯。
- Hypothesis 必须允许被反驳。
- Conclusion 必须说明证据边界。
- Recommendation 不应被描述为已执行操作。

## 15. 领域本体与技术模型映射原则

### 15.1 领域本体不等于数据库模型

本体负责定义概念和语义关系。

数据库模型负责解决：

- 持久化。
- 查询效率。
- 索引。
- 事务。
- 数据分区。
- 生命周期管理。

两者应保持语义一致，但不要求一一对应。

### 15.2 领域本体不等于 Rust 类型体系

Rust 类型可以采用：

- Struct。
- Enum。
- Newtype。
- Trait。
- Generic。
- Tagged Union。

具体映射由 JPA-07 技术架构定义。

### 15.3 在线与离线统一

在线采集和离线文件分析应尽可能映射到相同领域对象。

例如：

- 在线 JFR 采集和离线 JFR 文件解析产生相同语义的 JFR Event。
- 在线 JVM 指标与历史指标文件映射为相同 Metric Observation。
- 不同来源的 CPU Profile 通过统一 Profile 语义表达。

无法统一的来源特性必须保留来源专属扩展字段或类型。

## 16. 本体扩展规则

新增领域概念必须遵循：

1. 优先复用现有顶层概念。
2. 明确概念定义和业务边界。
3. 明确 Domain 与 Range。
4. 定义关系基数。
5. 明确身份语义。
6. 明确时间语义。
7. 明确来源与溯源要求。
8. 定义一致性约束。
9. 评估与既有本体的兼容性。
10. 更新相关本体目录和版本记录。

不得仅因为增加一个采集字段就创建新的领域实体。

## 17. 领域本体验收标准

| 编号 | 验收项 | 验收要求 |
|---|---|---|
| AC-001 | 顶层概念 | 定义完整的 JVM 性能分析顶层概念体系 |
| AC-002 | 实体分类 | 明确运行主体、观测、数据、分析和诊断实体 |
| AC-003 | 关系模型 | 核心关系具有明确语义和方向 |
| AC-004 | 身份体系 | 区分领域身份和外部运行时标识 |
| AC-005 | 时间语义 | 区分事件、观测、采集和处理时间 |
| AC-006 | 数据来源 | 具备完整来源与溯源机制 |
| AC-007 | 数据质量 | 能够区分缺失、未知、失败和零值 |
| AC-008 | 诊断语义 | 区分 Finding、Hypothesis、Evidence 和 Conclusion |
| AC-009 | 在线离线统一 | 支持在线采集与离线分析共享语义 |
| AC-010 | 扩展能力 | 能够支持后续专业本体扩展 |
| AC-011 | 技术独立 | 不将本体直接绑定到数据库或 Rust 类型 |
| AC-012 | 可追溯性 | 分析结果能够追溯原始数据和处理过程 |

## 18. 后续本体规范规划

| 编号 | 文档名称 | 主要定义 |
|---|---|---|
| JPA-02-001 | JVM 性能分析领域本体规范 | 顶层概念、关系和一致性约束 |
| JPA-02-002 | JVM 实例与运行环境本体规范 | JVM、进程、主机、容器、JDK |
| JPA-02-003 | CPU 与 Profile 本体规范 | CPU、样本、调用栈、Profile |
| JPA-02-004 | 内存与对象引用本体规范 | Heap、对象、引用、GC Root、Dominator |
| JPA-02-005 | GC 事件本体规范 | GC Cause、GC Event、Pause、Collector |
| JPA-02-006 | 线程与锁本体规范 | Thread、Virtual Thread、Lock、Wait |
| JPA-02-007 | 类与方法本体规范 | Class、ClassLoader、Method、Call |
| JPA-02-008 | Trace 与 Span 本体规范 | Trace、Span、Context、传播关系 |
| JPA-02-009 | JVM 事件本体规范 | JFR Event、Safepoint、JIT、VM Operation |
| JPA-02-010 | 性能诊断与证据本体规范 | Finding、Evidence、Hypothesis、Conclusion |
| JPA-02-011 | 时间与关联语义规范 | 时间基准、时间窗口、跨源关联 |
| JPA-02-012 | 统一性能数据模型规范 | 跨域统一数据模型及标准化映射 |

---

**文档结束**