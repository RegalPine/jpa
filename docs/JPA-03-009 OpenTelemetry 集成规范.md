# JPA-03-009 OpenTelemetry 集成规范

| 文档属性 | 内容 |
|---|---|
| 文档编号 | JPA-03-009 |
| 文档名称 | OpenTelemetry 集成规范 |
| 所属系列 | Java Performance Intelligence Architecture（JPA） |
| 所属架构域 | JPA-03 采集与集成架构 |
| 版本 | V1.0 |
| 状态 | 初稿 |
| 技术实现语言 | Rust |
| 适用范围 | OpenTelemetry Trace、Metrics、Logs 数据接入 |
| 上游规范 | JPA-03-001《JVM 数据采集总体规范》 |
| 关联规范 | JPA-01-008《调用链分析业务规范》、JPA-02-008《Trace 与 Span 本体规范》、JPA-02-011《时间与关联语义规范》、JPA-02-012《统一性能数据模型规范》 |
| 下游规范 | JPA-04-009《Trace 关联分析规范》 |

---

## 1. 概述

### 1.1 建设背景

Java 性能问题通常不仅发生在 JVM 内部，也会表现为应用请求延迟、服务间调用变慢、数据库访问阻塞、消息处理积压等业务运行问题。

JVM 原生性能数据能够说明：

- CPU 在哪里消耗。
- 哪些方法执行时间较长。
- 哪些线程发生阻塞。
- GC 是否产生较长暂停。
- 堆内存和对象分配是否异常。
- JVM 内部活动是否影响应用执行。

但这些数据并不天然具备完整的业务请求上下文。

OpenTelemetry 提供跨服务、跨进程、跨语言的可观测性数据标准，可以为 Java 性能分析平台提供：

- 分布式 Trace。
- Span 调用关系。
- 服务和资源属性。
- 请求延迟。
- 错误信息。
- Metrics。
- Logs。
- 上下文传播信息。

通过 OpenTelemetry 与 JVM 原生性能数据关联，可以从业务请求入口逐步定位到服务、线程、方法、JVM 事件和系统资源。

### 1.2 建设目标

建立 OpenTelemetry 数据接入体系，实现：

1. 支持 OTLP 标准数据协议。
2. 支持 Trace、Metrics、Logs 三类数据。
3. 支持 OTLP/gRPC 和 OTLP/HTTP。
4. 支持外部 OpenTelemetry Collector 转发。
5. 支持 Java OpenTelemetry SDK 和 Java Agent 产生的数据。
6. 建立统一 Trace、Span 和资源属性模型。
7. 支持上下文传播信息提取。
8. 支持 Trace 与 JVM 性能数据关联。
9. 支持 Metrics 与 JVM 原生指标对照。
10. 支持 Logs 与 Trace、JVM 事件关联。
11. 支持离线 OTLP 数据导入。
12. 支持数据质量、采样和隐私治理。

### 1.3 产品定位

OpenTelemetry 在本产品中的定位是：

**外部应用可观测性数据的标准接入与关联能力。**

它不是：

- JVM Profiling 引擎。
- JVM 内部事件采集器。
- Java 字节码分析引擎。
- 完整的日志平台。
- 完整的 APM 服务端。
- 自动化服务网格管理平台。

产品应聚焦性能分析所需要的 Trace、Metrics、Logs 数据，而不追求复制完整的 OpenTelemetry 后端生态。

### 1.4 核心设计原则

| 原则 | 要求 |
|---|---|
| 标准协议优先 | 优先采用 OTLP |
| 接入与分析分离 | 协议接入不直接承担根因分析 |
| 多源数据统一 | 不同来源映射到统一领域模型 |
| 上下文保真 | 保留 Trace ID、Span ID、Parent Span ID |
| 资源语义保真 | 保留 Resource 和 Scope 信息 |
| 时间语义明确 | 区分事件时间、采集时间和处理时间 |
| 采样语义明确 | 不将采样数据误认为完整数据 |
| 隐私保护 | 遵循数据最小化和脱敏要求 |
| 兼容性可控 | 不绑定单一 SDK 或 Collector 实现 |
| 证据可追溯 | 标准化数据可追溯原始 OTLP 数据 |

---

## 2. OpenTelemetry 数据接入范围

### 2.1 三类信号

OpenTelemetry 定义三类主要可观测性信号：

| 信号 | 核心对象 | 在本产品中的价值 |
|---|---|---|
| Traces | Trace、Span、Span Event、Link | 请求路径和调用延迟分析 |
| Metrics | Metric、Data Point、Exemplar | 服务指标与 JVM 指标对照 |
| Logs | Log Record | 错误事件和运行日志关联 |

三类信号应共享 Resource、Instrumentation Scope、时间语义和上下文关联能力。

### 2.2 Traces

重点接入：

- Trace ID。
- Span ID。
- Parent Span ID。
- Span Name。
- Span Kind。
- Start Time。
- End Time。
- Status。
- Attributes。
- Events。
- Links。
- Resource Attributes。
- Instrumentation Scope。

### 2.3 Metrics

重点接入：

- Gauge。
- Sum。
- Histogram。
- Exponential Histogram。
- Summary（如来源支持）。
- Data Point。
- Exemplars。
- Temporality。
- Aggregation Temporality。
- Monotonicity。

重点关注：

- HTTP 请求数。
- HTTP 请求延迟。
- 错误率。
- 服务吞吐量。
- 数据库调用耗时。
- 线程池指标。
- JVM 内存指标。
- JVM GC 指标。
- 应用自定义指标。

### 2.4 Logs

重点接入：

- Timestamp。
- Observed Timestamp。
- Severity Number。
- Severity Text。
- Body。
- Attributes。
- Trace ID。
- Span ID。
- Resource。
- Instrumentation Scope。

Logs 的接入重点是性能诊断关联，而不是建设通用日志检索平台。

### 2.5 不纳入 V1.0 的范围

以下能力不作为本规范的核心实现范围：

- 完整 OpenTelemetry Collector 替代实现。
- 完整日志索引和搜索服务。
- 完整指标时序数据库。
- 完整服务网格管理。
- 自动管理用户的 OpenTelemetry SDK 配置。
- 自动修改用户应用的埋点代码。
- 完整跨语言 APM 产品。

---

## 3. OpenTelemetry 接入架构

### 3.1 总体架构

```mermaid
flowchart TB
    A[Java Application] --> B[OpenTelemetry SDK]
    A --> C[OpenTelemetry Java Agent]
    B --> D[OTLP Exporter]
    C --> D
    D --> E[OpenTelemetry Collector]
    D --> F[Direct OTLP Receiver]
    E --> F
    E --> G[External OTLP Gateway]
    G --> F
    F --> H[Protocol Adapter]
    H --> I[OTLP Decoder]
    I --> J[Resource Resolver]
    J --> K[Signal Normalizer]
    K --> L[Trace Metrics Logs]
    L --> M[Unified Data Model]
    M --> N[Correlation Engine]
    N --> O[Performance Analysis]
```

### 3.2 接入模式

支持以下模式：

| 模式 | 说明 | 适用场景 |
|---|---|---|
| Direct OTLP | 应用直接发送到产品 | 小型部署、开发环境 |
| Collector Forwarding | Collector 转发到产品 | 生产环境 |
| Gateway Forwarding | 统一网关转发 | 多服务、多环境 |
| File Import | 导入离线数据 | 故障复盘 |
| External Backend Export | 从外部可观测平台导出 | 历史数据分析 |

### 3.3 Direct OTLP

产品提供可选 OTLP Receiver。

接收端负责：

- 接收 OTLP 请求。
- 验证协议。
- 解码数据。
- 验证资源和信号结构。
- 进行必要的身份校验。
- 将数据写入标准化管道。

Direct OTLP 不应成为默认生产环境部署方式。对于大型系统，优先建议通过独立 OpenTelemetry Collector 转发。

### 3.4 Collector Forwarding

推荐部署方式：

```mermaid
flowchart LR
    A[Java Service A] --> D[OTel Collector]
    B[Java Service B] --> D
    C[Java Service C] --> D
    D --> E[Java Performance Platform]
```

Collector 可以承担：

- 接收。
- 批量处理。
- 重试。
- 内存保护。
- 过滤。
- 属性处理。
- 采样。
- 数据转发。

本产品不应要求用户必须使用某一特定发行版的 Collector。

### 3.5 接入层职责边界

OTLP Receiver 不负责：

- 计算完整 Trace 的业务含义。
- 推断 JVM 根因。
- 自动认定 Span 延迟由 GC 导致。
- 生成 JVM 方法调用树。
- 进行 CPU Profile 聚合。

这些工作由标准化层和后续分析引擎承担。

---

## 4. OTLP 协议支持

### 4.1 协议范围

V1.0 支持：

| 协议 | 传输 | 优先级 |
|---|---|---|
| OTLP/gRPC | HTTP/2 + Protobuf | P0 |
| OTLP/HTTP | HTTP + Protobuf | P0 |
| OTLP/HTTP | HTTP + JSON | P1 |
| 非 OTLP 自定义协议 | 其他 | 不在 V1.0 范围 |

### 4.2 OTLP 信号接口

需要支持标准 OTLP Export 请求：

```text
TraceService.Export
MetricsService.Export
LogsService.Export
```

分别接收：

- ExportTraceServiceRequest。
- ExportMetricsServiceRequest。
- ExportLogsServiceRequest。

响应应符合 OTLP 协议要求。

### 4.3 协议处理流程

```text
HTTP/gRPC Request
    -> Authentication
    -> Content-Type Validation
    -> Payload Decode
    -> OTLP Schema Validation
    -> Resource Validation
    -> Signal Dispatch
    -> Normalization
    -> Persistence
    -> Export Response
```

### 4.4 协议兼容性

必须记录：

- OTLP 协议类型。
- 协议版本信息（如果可获得）。
- Protobuf Schema 版本。
- Receiver 版本。
- 兼容性告警。

不能假定所有客户端使用完全相同的 OpenTelemetry SDK 版本。

对于未知字段，应根据 Protobuf 兼容性规则处理，不得因为出现可忽略的扩展字段就拒绝整个请求。

### 4.5 OTLP 数据完整性

OTLP 请求可能包含部分成功信息。

系统应正确处理：

- 成功接收。
- 部分拒绝。
- 无法解码。
- 资源限制。
- 数据超限。
- 持久化失败。

接收响应不能在数据尚未可靠进入接收保障边界时虚报成功。

---

## 5. Resource 与 Instrumentation Scope

### 5.1 Resource 模型

OpenTelemetry Resource 用于描述产生数据的实体。

常见属性包括：

- `service.name`
- `service.namespace`
- `service.version`
- `service.instance.id`
- `deployment.environment.name`
- `host.name`
- `host.id`
- `container.id`
- `k8s.namespace.name`
- `k8s.pod.name`
- `process.pid`
- `process.executable.name`
- `process.runtime.name`
- `process.runtime.version`
- `process.runtime.description`

具体属性应遵循适用的 OpenTelemetry Semantic Conventions 版本。

### 5.2 Resource Identity

产品需要区分：

- Service Identity。
- Service Instance Identity。
- Process Identity。
- JVM Instance Identity。
- Host Identity。
- Container Identity。
- Deployment Identity。

不能将 `service.name` 直接当作 JVM 实例唯一身份。

一个 Service 可以包含多个 JVM 实例。

一个 JVM 实例也可能在多个部署上下文中产生数据。

### 5.3 JVM 实例关联

优先依据：

1. 明确配置的 JVMInstance ID。
2. `service.instance.id` 与部署身份的稳定映射。
3. Process PID、Host、Container 和时间窗口。
4. JVM 启动时间和运行时信息。
5. 采集任务上下文。

如果无法建立可靠映射，应保留未关联状态。

不能仅通过 PID 将历史 Trace 永久关联到当前 JVM 实例，因为 PID 可能复用。

### 5.4 Resource Attributes

必须保留：

- 原始 Resource Attributes。
- 标准化 Resource Attributes。
- 属性类型。
- 原始数据来源。
- 规范化版本。
- 映射结果。

不能在标准化过程中静默删除未知属性。

### 5.5 Instrumentation Scope

Instrumentation Scope 用于描述产生遥测数据的 instrumentation。

必须保留：

- Name。
- Version。
- Schema URL。
- Attributes（如适用）。

Instrumentation Scope 不等于 Java Class、Java Package 或业务服务身份。

---

## 6. Trace 数据接入

### 6.1 Trace 基本模型

```text
Trace
├── TraceId
├── Resource
├── ServiceSet
├── SpanSet
├── StartTime
├── EndTime
├── Duration
├── Completeness
└── QualityMetadata
```

### 6.2 Span 模型

```text
Span
├── TraceId
├── SpanId
├── ParentSpanId
├── Name
├── Kind
├── StartTime
├── EndTime
├── Duration
├── Status
├── Attributes
├── Events
├── Links
├── Resource
├── InstrumentationScope
└── SourceMetadata
```

### 6.3 Span Kind

支持：

- INTERNAL。
- SERVER。
- CLIENT。
- PRODUCER。
- CONSUMER。

Span Kind 是对操作角色的描述，不应直接等同于具体 Java 方法类型。

### 6.4 Trace ID 与 Span ID

必须验证：

- Trace ID 长度和有效性。
- Span ID 长度和有效性。
- Parent Span ID。
- 空值和无效标识。
- Span 之间的引用关系。

标准 Trace ID 和 Span ID 必须保留原始二进制语义。

展示时可采用标准十六进制形式。

不得通过服务名称或 Span 名称重新生成 Trace ID。

### 6.5 Span 时间

Span 时间使用明确的开始和结束时间。

需要保留：

- Start Timestamp。
- End Timestamp。
- Duration。
- Timestamp Precision。
- Clock Source（如可知）。
- Observed Timestamp（如果来源提供）。

如果结束时间早于开始时间，应标记数据异常，不得静默修正。

### 6.6 Span Status

支持：

- UNSET。
- OK。
- ERROR。

必须保留原始 Status 和相关描述。

Status=ERROR 不等于性能异常。

Status=OK 也不代表请求没有性能问题。

### 6.7 Span Events

Span Event 应保留：

- Name。
- Timestamp。
- Attributes。

典型事件可能包括：

- Exception。
- Retry。
- Message Processing。
- 自定义业务事件。

异常事件不能自动等同于 JVM 故障。

### 6.8 Span Links

Span Link 用于表示非 Parent-Child 形式的关联关系。

必须保留：

- Linked Trace ID。
- Linked Span ID。
- Link Attributes。
- Link Context。

不得把 Link 强行转换为 Parent-Child。

### 6.9 Trace 组装

Span 可能：

- 延迟到达。
- 乱序到达。
- 缺失父 Span。
- 仅保留部分采样结果。
- 被不同服务分批发送。

因此 Trace 组装必须支持：

- 部分 Trace。
- 延迟 Span。
- 缺失 Parent。
- 跨服务 Span。
- 不完整 Trace。
- 超时关闭。
- 后续补充。

不能因为 Parent Span 缺失就拒绝子 Span。

### 6.10 Trace 完整性

```text
TraceCompleteness
├── Complete
├── Partial
├── Sampled
├── LateArrival
├── MissingParent
├── MissingChild
└── Unknown
```

这些状态不一定互斥。

实现时应区分完整性状态与采样状态，避免将所有不完整原因合并成单一枚举。

---

## 7. Trace Context 与上下文传播

### 7.1 W3C Trace Context

优先支持 W3C Trace Context。

重点识别：

- `traceparent`
- `tracestate`

`traceparent` 包含：

- Version。
- Trace ID。
- Parent ID。
- Trace Flags。

### 7.2 Baggage

支持 W3C Baggage 的接收和保留。

Baggage 可能包含：

- 业务上下文。
- 租户标识。
- 请求分类。
- 其他应用自定义属性。

Baggage 可能包含敏感数据。

产品必须：

- 限制属性数量。
- 限制单个属性大小。
- 支持敏感字段过滤。
- 避免将 Baggage 无限制复制到所有分析结果。

### 7.3 上下文传播与 JVM 关联

Trace Context 本身不包含 JVMInstance ID。

因此需要通过 Resource、Process、Service Instance 和采集环境建立 JVM 身份关联。

不能将 Trace ID 当作 JVM 实例标识。

### 7.4 异步传播

Java 应用可能通过：

- Executor。
- CompletableFuture。
- Reactive Framework。
- 消息队列。
- 线程池。
- 虚拟线程。

进行异步任务传播。

产品应尊重 OpenTelemetry 已经提供的 Parent、Link 和 Context 信息。

对于无法从 OTLP 数据中确认的线程传播关系，不得通过时间重叠自行构造因果调用关系。

---

## 8. Metrics 数据接入

### 8.1 Metrics 模型

```text
Metric
├── Name
├── Description
├── Unit
├── MetricType
├── Temporality
├── Monotonicity
├── Resource
├── InstrumentationScope
└── DataPoints
```

### 8.2 指标类型

支持：

| 类型 | 说明 |
|---|---|
| Gauge | 当前测量值 |
| Sum | 累计或区间求和值 |
| Histogram | 分布统计 |
| Exponential Histogram | 指数分桶直方图 |
| Summary | 摘要统计（如来源提供） |

### 8.3 Temporality

必须支持：

- Cumulative。
- Delta。

不同 Temporality 的数据不能直接混合计算。

例如：

Cumulative Sum 通常表达从某一起始点累积的数值。

Delta Sum 表达某个时间区间内的增量。

### 8.4 Metric Data Point

必须保留：

- Start Time。
- Time。
- Value。
- Attributes。
- Exemplars。
- Flags。
- Temporality。

### 8.5 Exemplars

Exemplar 可以将指标数据点与 Trace 或 Span 关联。

必须保留：

- Trace ID。
- Span ID。
- Sampled Flag。
- Value。
- Timestamp。
- Filtered Attributes。

Exemplar 是一种关联线索，不代表该 Trace 一定完整，也不代表指标异常必然由该 Trace 引起。

### 8.6 与 JVM Metrics 对照

可能关联的指标包括：

- JVM Heap Used。
- JVM Heap Committed。
- JVM Heap Max。
- JVM GC Duration。
- JVM GC Count。
- JVM Thread Count。
- JVM Class Count。
- JVM CPU Usage。
- JVM Runtime Uptime。

需要注意不同 Instrumentation 的指标命名、单位和语义可能存在差异。

不得仅凭名称相同就合并指标。

### 8.7 指标语义注册表

建议建立 Metric Semantic Registry。

每个标准指标定义：

- Canonical Metric Name。
- Semantic Description。
- Unit。
- Instrument Type。
- Aggregation Semantics。
- Temporality。
- Attribute Schema。
- Source Mapping。
- Compatibility Version。

---

## 9. Logs 数据接入

### 9.1 Log Record 模型

```text
OtelLogRecord
├── Timestamp
├── ObservedTimestamp
├── SeverityNumber
├── SeverityText
├── Body
├── Attributes
├── TraceId
├── SpanId
├── Flags
├── Resource
├── InstrumentationScope
└── SourceMetadata
```

### 9.2 时间字段

必须区分：

- Timestamp：事件发生时间。
- ObservedTimestamp：采集或观测时间。

两者不能混为一谈。

### 9.3 Severity

保留：

- Severity Number。
- Severity Text。

不得只保留字符串形式。

### 9.4 Log Body

Log Body 可能是：

- 字符串。
- 数值。
- 布尔值。
- Bytes。
- Structured AnyValue。

必须保留原始类型和必要的结构信息。

### 9.5 Trace 关联

当 Log Record 提供 Trace ID 和 Span ID 时，可以关联到对应 Span。

若只提供 Trace ID，则只能建立 Trace 级关联。

若没有上下文标识，不得仅凭日志文本中的某个业务编号推断 Trace 关系。

### 9.6 日志范围

本产品只需要满足性能分析所需的日志接入、上下文关联和证据保存。

大规模全文检索、日志聚类和通用日志管理不属于本规范的核心职责。

---

## 10. Java OpenTelemetry 集成

### 10.1 支持方式

支持以下 Java 应用接入模式：

1. OpenTelemetry Java Agent。
2. OpenTelemetry Java SDK。
3. OpenTelemetry API。
4. OpenTelemetry Collector 转发。

### 10.2 Java Agent

Java Agent 适合在不大幅修改应用代码的情况下采集常见框架调用。

可能覆盖：

- HTTP Server。
- HTTP Client。
- JDBC。
- Messaging。
- Servlet。
- RPC Framework。
- 常见 Java Web Framework。

具体支持范围由 OpenTelemetry Java Instrumentation 版本决定。

产品不应宣称所有 Java 框架都能自动获得完整 Trace。

### 10.3 Java SDK

用户可以通过 Java SDK 自定义：

- Span。
- Attribute。
- Event。
- Metric。
- Context。
- Baggage。

产品只负责标准 OTLP 数据接入，不要求用户必须采用某种埋点编程模型。

### 10.4 Java Agent 与 JVM Profiler 的区别

| 能力 | OpenTelemetry Java Agent | JVM Profiler |
|---|---|---|
| HTTP 请求 Trace | 擅长 | 非核心 |
| 跨服务调用关系 | 擅长 | 需要外部上下文 |
| 业务 Span | 擅长 | 通常无法自动理解 |
| 方法 CPU 消耗 | 不直接提供完整能力 | 核心能力 |
| CPU Flame Graph | 非核心 | 核心能力 |
| 对象分配采样 | 依赖扩展，不是通用核心能力 | 可集成专业采集器 |
| GC 事件 | 可通过相关 instrumentation 提供部分信息 | 直接分析 JVM 数据 |
| 线程栈分析 | 有限 | 核心能力 |
| 锁竞争分析 | 有限 | 核心能力 |

两者互补，不应相互替代。

### 10.5 与本产品运行时探针的边界

本产品后续可能提供自有 Java Agent 或 JVMTI Agent。

这些 Agent 应与 OpenTelemetry Java Agent 保持清晰边界。

不得因为双方都使用 Java Instrumentation 就将其合并成一个不可分离的组件。

---

## 11. Trace 与 JVM 性能数据关联

### 11.1 关联目标

建立以下关联：

```mermaid
flowchart TB
    A[Trace]
    B[Span]
    C[Java Method]
    D[Thread]
    E[CPU Profile]
    F[GC Event]
    G[Thread Dump]
    H[Lock Event]
    I[JVM Metrics]

    A --> B
    B -. Context Correlation .-> C
    B -. Time Correlation .-> E
    B -. Time Correlation .-> F
    B -. Identity Correlation .-> D
    B -. Time Correlation .-> G
    B -. Time Correlation .-> H
    A -. Resource Correlation .-> I
```

### 11.2 关联类型

定义：

| 类型 | 说明 |
|---|---|
| Trace Parent Relation | Trace 内父子关系 |
| Trace Link Relation | Span Link 关系 |
| JVM Instance Relation | Span 所属 JVM 实例 |
| Thread Relation | Span 与线程关系 |
| Method Relation | Span 与方法执行关系 |
| Time Relation | Span 与性能事件时间关联 |
| Metric Exemplar Relation | 指标与 Trace 关联 |
| Log Context Relation | 日志与 Trace/Span 关联 |

### 11.3 Trace 与 CPU Profile

可以通过以下方式建立关联：

- JVM 实例身份。
- Span 时间范围。
- Profile 时间范围。
- 线程身份。
- 线程采样栈。
- 方法身份。
- 采样来源。

如果 CPU Profile 只提供进程级样本，不能直接断言样本属于某个 Span。

只有具备可靠线程、上下文或方法执行边界证据时，才能建立更细粒度的关联。

### 11.4 Trace 与 Thread

理想情况下，Span 能关联到执行它的线程。

但 OTLP Span 并不保证提供线程 ID。

可用信息可能来自：

- Span Attributes。
- Java Agent 扩展属性。
- 自有 Agent。
- JFR Event。
- Thread Profile。
- 运行时上下文采集。

必须明确线程 ID 的来源、命名空间和生命周期。

不能将不同进程中的相同数字 Thread ID 当作同一个线程。

### 11.5 Trace 与 GC Event

可分析：

- GC Pause 是否与 Span 执行时间重叠。
- Span 是否跨越 GC Pause。
- GC Pause 是否可能影响服务请求延迟。
- 某段时间内 GC 活动是否与延迟异常共同出现。

但应区分：

- 时间重叠。
- 线程受到暂停影响。
- 请求延迟变化。
- GC 是实际性能根因。

以上属于不同证据层级。

### 11.6 Trace 与方法

Span 与 Java Method 并不是天然一一对应。

一个 Span 可以包含多个方法调用。

一个方法也可能执行多个 Span 相关操作。

需要通过自有运行时探针、JFR、Profiler 或显式埋点获得可靠的关联信息。

不能将 Span Name 直接视为 Java Method Name。

---

## 12. 数据采样与完整性

### 12.1 采样类型

需要识别：

- Head Sampling。
- Parent-Based Sampling。
- Trace ID Ratio Sampling。
- Tail Sampling。
- SDK 或 Collector 自定义采样。
- Exemplar 采样。

### 12.2 采样状态

Trace 数据应记录：

- Sampled Flag。
- Sampling Configuration（如可获得）。
- Sampling Decision（如可获得）。
- Source Metadata。

### 12.3 采样语义

必须明确：

- 没有收到 Trace，不代表请求没有发生。
- 收到部分 Span，不代表完整 Trace。
- Sampled Trace 不代表全量请求。
- Tail Sampling 可能造成 Span 延迟到达。
- 不同服务可能使用不同采样策略。

### 12.4 数据丢失

可能的丢失位置包括：

- Java SDK。
- Java Agent。
- Exporter。
- 网络。
- Collector。
- Receiver。
- 解析和标准化管道。
- 存储系统。

产品应在可观测范围内记录接收量、拒绝量、处理失败量和积压量。

无法观察到的上游丢失应标记为未知，而不是报告为零。

---

## 13. 数据质量管理

### 13.1 质量维度

```text
OtelDataQuality
├── ProtocolValidity
├── SchemaCompatibility
├── ResourceCompleteness
├── ContextValidity
├── TimestampQuality
├── TraceCompleteness
├── MetricSemanticValidity
├── LogContextValidity
├── SamplingMetadata
└── SourceTraceability
```

### 13.2 常见质量问题

| 问题 | 处理 |
|---|---|
| Trace ID 无效 | 拒绝或隔离对应记录 |
| Span ID 无效 | 拒绝或隔离对应记录 |
| Parent Span 缺失 | 保留 Span 并标记 |
| Span 时间异常 | 标记时间质量问题 |
| Resource 缺失 | 使用受控默认状态，不伪造身份 |
| 指标单位缺失 | 保留原始值并标记 |
| Temporality 未知 | 不执行不安全聚合 |
| Log Trace Context 无效 | 保留日志，跳过上下文关联 |
| 未知属性 | 保留 |
| Schema URL 不兼容 | 记录兼容性告警 |

### 13.3 质量报告

每个数据集应能够生成：

- 接收记录数量。
- 成功标准化数量。
- 拒绝数量。
- 无效上下文数量。
- 缺失 Resource 数量。
- 不完整 Trace 数量。
- 时间异常数量。
- 未知属性数量。
- 采样信息缺失数量。

---

## 14. 性能与资源控制

### 14.1 Receiver 资源控制

必须配置：

- 最大请求体大小。
- 最大并发请求数。
- 最大解码深度。
- 最大 Resource 数量。
- 最大 Span 数量。
- 最大 Attributes 数量。
- 最大单个 Attribute 大小。
- 最大批量数据点数量。
- 最大队列长度。
- 最大接收速率。

### 14.2 背压机制

当内部处理能力不足时，应支持：

- 有界队列。
- 请求限流。
- 背压。
- 部分拒绝。
- Retryable Error。
- 非 Retryable Error。

必须遵守 OTLP 协议规定的响应语义，避免客户端因错误重试造成请求风暴。

### 14.3 批处理

支持批量：

- 解码。
- 标准化。
- 存储。
- 质量统计。

批处理不得改变 Span 的原始时间和上下文语义。

### 14.4 高基数控制

以下属性可能产生高基数：

- 用户 ID。
- 订单 ID。
- 请求 URL。
- 动态路由参数。
- SQL 参数。
- 任意业务自定义标签。

必须支持：

- 属性数量限制。
- 属性长度限制。
- 高基数告警。
- 可配置过滤。
- 存储策略。

不得在未告知用户的情况下随意删除有诊断价值的属性。

---

## 15. 安全与隐私

### 15.1 数据敏感性

OpenTelemetry 数据可能包含：

- 用户标识。
- 请求参数。
- HTTP Header。
- URL。
- SQL。
- 异常堆栈。
- Baggage。
- 业务上下文。

这些内容可能涉及个人信息、商业机密和认证凭据。

### 15.2 数据最小化

接入时应支持：

- 属性白名单。
- 属性黑名单。
- 敏感字段脱敏。
- Header 过滤。
- URL 参数过滤。
- SQL 参数过滤。
- Baggage 限制。
- 日志 Body 过滤。

### 15.3 身份认证

OTLP Receiver 应支持：

- TLS。
- mTLS（可选）。
- API Token。
- 受控的身份凭证。
- 接入端身份与数据集权限绑定。

具体认证方式由产品部署模式决定。

### 15.4 授权

应区分：

- 数据接入权限。
- 数据查询权限。
- 原始数据查看权限。
- 敏感属性查看权限。
- 数据导出权限。
- 数据删除权限。

### 15.5 审计

至少记录：

- 接入端身份。
- 接入时间。
- 接入协议。
- 数据集。
- 接收数量。
- 拒绝数量。
- 配置变更。
- 数据导出。
- 敏感数据访问。

---

## 16. 离线数据导入

### 16.1 建设目标

除在线 OTLP 接收外，产品应支持离线导入历史可观测性数据。

典型场景：

- 生产故障复盘。
- 历史请求分析。
- 服务性能回归。
- Trace 与 JVM Profile 联合分析。
- 不同时间段性能比较。

### 16.2 导入范围

V1.0 优先支持：

- OTLP Protobuf 导出数据。
- OTLP JSON 表示（能力允许时）。
- 用户从外部系统导出的标准化 Trace 数据。

不应将所有厂商专有导出格式都视为 OTLP 标准格式。

### 16.3 离线处理流程

```mermaid
flowchart TD
    A[Import Artifact] --> B[Artifact Registry]
    B --> C[Format Detection]
    C --> D[OTLP Parser]
    D --> E[Parsed Dataset]
    E --> F[Resource Resolution]
    F --> G[Trace Assembly]
    G --> H[Quality Validation]
    H --> I[Correlation Analysis]
    I --> J[Diagnostic Report]
```

### 16.4 与统一 Dump 入口的关系

OTLP 离线数据属于统一诊断数据资产体系，但不应把 Trace 文件错误标记为 HPROF 或 Thread Dump。

统一 Artifact Registry 应支持：

- Artifact Type。
- Format。
- Source。
- Parser。
- Dataset。
- Parse Task。
- Analysis Task。

不同数据类型使用不同 Parser，通过统一数据模型进入分析流程。

---

## 17. 存储模型

### 17.1 存储原则

OTLP 数据规模可能很大。

产品不应默认把所有原始 Span、Metric Data Point 和 Log Record 永久存储在 SQLite 中。

需要根据规模选择：

- SQLite：元数据、任务、配置、索引和小规模数据。
- 文件系统：原始导入文件和归档。
- Arrow/Parquet：大规模批量分析数据。
- 其他专用存储：后续可选扩展。

### 17.2 核心实体

```text
OtelSource
OtelReceiver
OtelResource
OtelInstrumentationScope
OtelTrace
OtelSpan
OtelSpanEvent
OtelSpanLink
OtelMetric
OtelMetricDataPoint
OtelExemplar
OtelLogRecord
OtelIngestionTask
OtelDataset
OtelQualityReport
OtelCorrelation
```

### 17.3 关键存储字段

#### Span

- Trace ID。
- Span ID。
- Parent Span ID。
- Name。
- Kind。
- Start Time。
- End Time。
- Status。
- Resource ID。
- Scope ID。
- Attributes Reference。
- Source Artifact ID。

#### Metric Data Point

- Metric ID。
- Data Point Type。
- Start Time。
- Time。
- Value。
- Unit。
- Temporality。
- Attributes Reference。
- Exemplar Reference。

#### Log Record

- Timestamp。
- Observed Timestamp。
- Severity。
- Body Reference。
- Trace ID。
- Span ID。
- Resource ID。
- Scope ID。

### 17.4 原始数据与标准化数据

应保留原始 OTLP Artifact 或可重建的原始数据引用。

标准化数据必须记录：

- Source ID。
- Artifact ID。
- Parser Version。
- Normalizer Version。
- Schema Version。
- Ingestion Time。

### 17.5 数据生命周期

支持：

- 接入保留。
- 标准化保留。
- Trace 保留。
- Metric 保留。
- Logs 保留。
- 归档。
- 删除。
- 数据集导出。

Trace、Metrics、Logs 的保留周期可以不同。

---

## 18. Rust 技术实现建议

### 18.1 模块划分

```text
opentelemetry/
├── domain/
│   ├── resource.rs
│   ├── scope.rs
│   ├── trace.rs
│   ├── span.rs
│   ├── metric.rs
│   ├── log.rs
│   ├── context.rs
│   └── quality.rs
├── protocol/
│   ├── otlp_grpc/
│   ├── otlp_http/
│   ├── protobuf/
│   └── json/
├── receiver/
│   ├── trace_receiver.rs
│   ├── metrics_receiver.rs
│   ├── logs_receiver.rs
│   └── receiver_config.rs
├── decoder/
│   ├── trace_decoder.rs
│   ├── metrics_decoder.rs
│   └── logs_decoder.rs
├── resource/
│   ├── resolver.rs
│   ├── identity.rs
│   └── semantic_mapping.rs
├── normalizer/
│   ├── trace_normalizer.rs
│   ├── metrics_normalizer.rs
│   └── logs_normalizer.rs
├── correlation/
│   ├── trace_context.rs
│   ├── jvm_identity.rs
│   ├── thread_context.rs
│   └── time_correlation.rs
├── quality/
│   ├── validator.rs
│   └── quality_report.rs
├── ingestion/
│   ├── pipeline.rs
│   └── backpressure.rs
└── application/
    ├── import_service.rs
    ├── receiver_service.rs
    ├── query_service.rs
    └── dataset_service.rs
```

### 18.2 协议实现策略

建议优先采用官方 OpenTelemetry Protocol 的 Protobuf 定义及兼容实现。

Rust 侧可以使用 Protobuf 代码生成工具和成熟的 HTTP/gRPC 生态。

需要注意：

- 协议层与领域模型分离。
- Protobuf 类型不直接作为持久化领域对象。
- 保留未知字段的兼容策略。
- 统一处理错误和部分成功。
- 协议版本升级需要回归测试。

**本仓库的实施口径（2026-12-03，P6 Stage 6.6 回写 ⇒ `docs/reports/JPA-P6-入口门禁判定与合规偏差.md` D-93）**：本节原文的「建议」在 P6 离线接入轮未被采纳——OTLP 解码采用**自研 protobuf wire reader + proto3 JSON 映射**，不引入 `prost` / `opentelemetry-proto` / `tonic`，不产出 `build.rs`、不把 `protoc` 纳入构建。三条理由：(1) 零新增外部依赖是本轮硬约束（O3）；(2) `build.rs` + `protoc` 会把生成物绑死在特定 protoc 版本上，破坏 `--offline` 全程与 CI 可复现；(3) 与仓库既有解析器同构（JFR / HPROF 皆自研解码）。代价是字段号表需人工转写，因此以下四项是本节的**强制约束**而非可选项：① 未知字段逐层保留并计数（字段 `unknown_field_count`，issue 码 `otlp_issue::UNKNOWN_FIELD_KEPT`；`AnyValue` 未识别分支另有 `unsupported_value_count` + `otlp_issue::ATTR_UNSUPPORTED`），绝不得把未知读成零值；② 长度与嵌套深度上限护栏（`MAX_LEN = 16 MiB` / `MAX_DEPTH = 64`）；③ 字段号表必须有独立钉桩测试（`poc/poc-12-trace/tests/otlp_field_table.rs`）与独立清单器交叉（`tests/fixtures/scripts/otlp-census.py`）；④ fuzz 第 6 目标 `parse_otel` 兜底。本轮只覆盖 **Trace 信号**的离线文件接入：Metrics / Logs 以 `SignalCounts::unsupported_total()` 计数并出 `otlp_issue::SIGNAL_UNSUPPORTED`（⇒ D-94）；gRPC / HTTP 在线接收器属 `collector-otel`，随 P7 在线门禁建档（⇒ D-92）。

### 18.3 核心 Trait

```rust
pub trait OtelSignalDecoder: Send + Sync {
    type Output;

    fn decode(
        &self,
        payload: &[u8],
    ) -> Result<Self::Output, DecodeError>;
}
```

标准化接口：

```rust
pub trait OtelNormalizer: Send + Sync {
    type Input;
    type Output;

    fn normalize(
        &self,
        input: Self::Input,
        context: &NormalizeContext,
    ) -> Result<Self::Output, NormalizeError>;
}
```

接收器接口：

```rust
pub trait OtelReceiver: Send + Sync {
    fn capabilities(&self) -> ReceiverCapability;

    async fn start(
        &self,
        config: ReceiverConfig,
    ) -> Result<ReceiverHandle, ReceiverError>;

    async fn shutdown(
        &self,
        handle: ReceiverHandle,
    ) -> Result<(), ReceiverError>;
}
```

实际实现需要根据选用的异步运行时和 gRPC 框架调整 Trait 设计。

### 18.4 依赖边界

协议模块不得直接依赖：

- UI。
- CLI。
- Agent 模型。
- 诊断报告模板。
- 具体 GC 分析算法。

协议接入通过统一应用服务对外提供。

---

## 19. 服务接口

### 19.1 Receiver 管理

```text
create_otel_receiver(config)
update_otel_receiver(receiver_id, config)
start_otel_receiver(receiver_id)
stop_otel_receiver(receiver_id)
get_otel_receiver_status(receiver_id)
```

### 19.2 数据导入

```text
import_otel_artifact(
    artifact,
    import_options
) -> ImportResult
```

### 19.3 Trace 查询

```text
query_traces(
    filters,
    time_range,
    pagination
) -> TracePage
```

### 19.4 Span 查询

```text
query_spans(
    trace_id,
    filters
) -> SpanCollection
```

### 19.5 Metrics 查询

```text
query_metrics(
    resource,
    metric_name,
    time_range
) -> MetricSeries
```

### 19.6 Logs 查询

```text
query_otel_logs(
    filters,
    time_range
) -> LogRecordPage
```

### 19.7 关联查询

```text
correlate_trace_with_jvm(
    trace_id,
    jvm_instance_id,
    correlation_options
) -> CorrelationResult
```

---

## 20. 测试与验收

### 20.1 协议兼容测试

覆盖：

- OTLP/gRPC。
- OTLP/HTTP Protobuf。
- OTLP/HTTP JSON（如纳入 V1.0）。
- Trace Export。
- Metrics Export。
- Logs Export。
- 部分成功响应。
- 非法请求。
- 未知字段。

### 20.2 Trace 测试

覆盖：

- 单 Span Trace。
- 多层 Parent-Child。
- 多服务 Trace。
- Span 乱序到达。
- Parent 缺失。
- Span Link。
- Trace 采样。
- 延迟 Span。
- 异常 Span。
- 非法 Trace ID。
- 时间戳异常。

### 20.3 Metrics 测试

覆盖：

- Gauge。
- Sum。
- Histogram。
- Exponential Histogram。
- Cumulative。
- Delta。
- Monotonic Sum。
- Exemplars。
- 不同单位。
- 高基数属性。

### 20.4 Logs 测试

覆盖：

- 不同 Severity。
- String Body。
- Structured Body。
- Timestamp。
- Observed Timestamp。
- Trace Context。
- Span Context。
- 未知 Attributes。

### 20.5 JVM 关联测试

覆盖：

- 单 JVM 实例。
- 多 JVM 实例。
- PID 复用。
- 容器部署。
- 多服务部署。
- Trace 与 JFR。
- Trace 与 CPU Profile。
- Trace 与 GC Log。
- Trace 与 Thread Dump。
- Trace 与 JVM Metrics。

### 20.6 资源与安全测试

覆盖：

- 大批量 OTLP 请求。
- 高并发接入。
- 超大请求体。
- 高基数数据。
- 队列积压。
- 接收端重启。
- 存储故障。
- 非法凭证。
- 敏感属性过滤。
- 数据集权限隔离。

### 20.7 验收标准

| 编号 | 验收项 | 标准 |
|---|---|---|
| OTEL-001 | OTLP/gRPC | 支持标准接入 |
| OTEL-002 | OTLP/HTTP | 支持标准接入 |
| OTEL-003 | Trace | 支持 Trace、Span、Event、Link |
| OTEL-004 | Metrics | 支持主要指标类型 |
| OTEL-005 | Logs | 支持标准 Log Record |
| OTEL-006 | Resource | 保留 Resource Attributes |
| OTEL-007 | Scope | 保留 Instrumentation Scope |
| OTEL-008 | Context | 保留 Trace Context |
| OTEL-009 | Trace 组装 | 支持乱序和部分 Trace |
| OTEL-010 | Sampling | 保留采样语义 |
| OTEL-011 | JVM 关联 | 支持可靠 JVM 身份关联 |
| OTEL-012 | 数据质量 | 输出质量报告 |
| OTEL-013 | 离线导入 | 支持历史数据导入 |
| OTEL-014 | 安全 | 支持认证、授权和敏感数据控制 |
| OTEL-015 | 背压 | 支持有界队列和限流 |
| OTEL-016 | 数据追溯 | 标准化数据可追溯来源 |

---

## 21. 版本演进规划

### 21.1 V1.0

重点完成：

- OTLP/gRPC。
- OTLP/HTTP Protobuf。
- Trace 接入。
- Metrics 接入。
- Logs 接入。
- Resource 和 Scope。
- Trace Context。
- Trace 组装。
- 基础采样语义。
- JVM 实例关联。
- 离线数据导入。
- 数据质量管理。
- 基础安全控制。

### 21.2 V1.1

增强：

- OTLP/HTTP JSON。
- 完整 Exponential Histogram 支持。
- 更丰富的 Semantic Conventions 映射。
- Trace 与 JFR 关联。
- Trace 与 CPU Profile 关联。
- Trace 与 GC Log 关联。
- 高基数分析。
- 多数据源统一查询。

### 21.3 V1.2

增强：

- Collector 配置辅助。
- 多租户接入。
- 高吞吐接入优化。
- 大规模 Trace 分析。
- 更丰富的上下文传播关联。
- 指标异常与 Trace 联合分析。
- 外部可观测性平台导入适配。

---

## 22. 架构决策记录

| 决策编号 | 决策 | 说明 |
|---|---|---|
| ADR-OTEL-001 | OTLP 作为首选接入协议 | 降低外部集成成本 |
| ADR-OTEL-002 | 支持 Trace、Metrics、Logs | 获取完整可观测性上下文 |
| ADR-OTEL-003 | 优先支持 Collector Forwarding | 适应生产环境部署 |
| ADR-OTEL-004 | Resource 与 Scope 独立建模 | 保留标准语义 |
| ADR-OTEL-005 | Trace 完整性显式建模 | 防止错误解释部分 Trace |
| ADR-OTEL-006 | 采样语义显式保留 | 避免将采样数据视为全量 |
| ADR-OTEL-007 | JVM 身份独立管理 | 避免错误合并进程和实例 |
| ADR-OTEL-008 | Trace 与 Profiler 互补 | 避免将 OTel 当作 JVM Profiler |
| ADR-OTEL-009 | 原始数据与标准化数据分离 | 支持重新处理和审计 |
| ADR-OTEL-010 | 接入与根因分析分离 | 保持模块职责清晰 |

---

## 23. 与其他规范的职责边界

| 规范 | 职责 |
|---|---|
| JPA-03-001 | 统一采集架构 |
| JPA-03-003 | JFR 数据接入 |
| JPA-03-005 | JVMTI Agent |
| JPA-03-006 | CPU Profiler 集成 |
| JPA-03-008 | GC Log 接入 |
| JPA-03-009 | OpenTelemetry 数据接入 |
| JPA-03-010 | 运行时探针和字节码增强 |
| JPA-02-008 | Trace 与 Span 领域本体 |
| JPA-02-011 | 时间与关联语义 |
| JPA-02-012 | 统一性能数据模型 |
| JPA-04-009 | Trace 关联分析 |
| JPA-04-012 | 性能根因分析引擎 |

---

## 24. 最终设计结论

OpenTelemetry 是 Java 性能分析平台连接业务请求、分布式服务和 JVM 运行时性能数据的重要桥梁。

产品应建立统一的 OpenTelemetry 接入子系统，支持：

1. OTLP/gRPC 与 OTLP/HTTP。
2. Trace、Metrics、Logs。
3. Resource 与 Instrumentation Scope。
4. W3C Trace Context。
5. Trace、Span、Event、Link。
6. Metric Data Point 与 Exemplar。
7. 标准 Log Record。
8. Java Agent 和 Java SDK 数据接入。
9. JVM 实例身份关联。
10. Trace 与 CPU、GC、线程、方法和 JVM 指标关联。
11. 采样和完整性管理。
12. 在线接入与离线导入。
13. 数据质量、安全和资源控制。

最终形成：

**OpenTelemetry Source → OTLP Receiver → Signal Normalization → Unified Data Model → JVM Correlation → Performance Analysis**

OpenTelemetry 提供业务上下文，JVM 原生采集提供运行时证据，两者结合构成完整的 Java 性能分析数据基础。