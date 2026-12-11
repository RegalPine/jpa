# JPA-02-008《Trace 与 Span 本体规范》

**文档编号**：JPA-02-008  
**文档名称**：Trace 与 Span 本体规范  
**版本**：V1.0  
**状态**：初稿  
**所属系列**：JPA-02 领域本体与数据模型

---

## 1. 编写目的

本规范定义 Java/JVM 性能分析平台中的分布式调用链领域本体，统一 Trace、Span、Span Context、Parent-Child、跨服务传播、异步执行、采样、调用拓扑及运行时关联语义。

主要目标：

1. 建立统一的 Trace 和 Span 身份模型。
2. 规范 Span 生命周期与时间语义。
3. 表达跨进程、跨服务和跨线程的调用关系。
4. 支持同步、异步、消息驱动及批处理调用模式。
5. 统一 OpenTelemetry 等调用链数据来源。
6. 建立 Trace 与 JVM、Thread、Method、CPU Profile、GC、Lock 等数据的关联模型。
7. 支持调用链延迟分析、错误分析和服务依赖分析。
8. 为性能根因分析提供可追溯的调用链证据。

## 2. 规范范围

### 2.1 包含范围

| 范围 | 核心概念 |
|---|---|
| 调用链 | Trace、Trace Identity |
| 调用单元 | Span、Span Event |
| 上下文 | Span Context、Trace Context |
| 关系 | Parent Span、Child Span、Link |
| 服务 | Service、Service Instance |
| 操作 | Operation、Endpoint |
| 传播 | Context Propagation、Baggage |
| 采样 | Sampling、Sampling Decision |
| 状态 | Span Status、Span Lifecycle |
| 时间 | Start Time、End Time、Duration |
| 错误 | Exception、Error Event |
| 拓扑 | Service Dependency、Call Graph |
| 关联 | Thread、Method、JVM、Profile |
| 数据来源 | OTel、OTLP、JFR 及其他追踪系统 |

### 2.2 不包含范围

- CPU Profile 本体：JPA-02-003。
- 线程与锁本体：JPA-02-006。
- 类与方法本体：JPA-02-007。
- JVM 内部事件：JPA-02-009。
- 性能诊断与证据：JPA-02-010。
- 时间与关联语义：JPA-02-011。
- OpenTelemetry 具体接入和转换：JPA-03-009。
- 调用链分析业务流程：JPA-01-008。

本规范负责定义调用链领域语义，不规定具体 OTLP 网络传输、SDK 初始化和 Collector 部署方案。

## 3. 设计原则

### 3.1 Trace 与 Span 分离

Trace 表示一次完整的逻辑请求或业务执行链。

Span 表示 Trace 中一个具有明确执行边界的工作单元。

一个 Trace 可以包含多个 Span，一个 Span 只能属于一个 Trace。

### 3.2 身份与显示名称分离

Trace ID 和 Span ID 是身份标识。

Service Name、Operation Name、Span Name 是描述信息。

名称不能作为唯一身份。

### 3.3 父子关系与时间重叠分离

Span 的 Parent-Child 关系表达逻辑调用关系。

时间重叠不代表父子关系。

两个 Span 即使时间上重叠，也可能没有直接调用关系。

### 3.4 逻辑执行与物理线程分离

一个 Span 可以跨线程执行。

一个线程也可以在不同时间执行多个 Span。

Span 不应绑定永久固定的 Thread Identity。

### 3.5 采样与完整性分离

采样后的 Trace 不一定包含完整调用链。

缺少 Child Span 不代表没有发生下游调用。

### 3.6 观测事实与推断分离

Span 数据是观测结果。

调用拓扑、瓶颈位置和性能根因可能需要进一步推断。

不能仅凭 Span 时间长度直接认定某个方法消耗了相同数量的 CPU 时间。

---

## 4. Trace 本体

### 4.1 Trace

Trace 表示一次具有统一追踪上下文的逻辑执行过程。

典型场景：

- HTTP 请求。
- RPC 请求。
- 数据库事务。
- 消息消费。
- 定时任务。
- 异步业务流程。
- 批处理任务。

建议属性：

| 属性 | 说明 |
|---|---|
| trace_id | Trace 全局标识 |
| root_span_id | 根 Span 标识 |
| trace_state | Trace 状态 |
| start_time | 起始时间 |
| end_time | 结束时间 |
| duration | 总持续时间 |
| service_count | 涉及服务数量 |
| span_count | 已观测 Span 数量 |
| sampling_state | 采样状态 |
| completeness | 完整性 |
| source | 数据来源 |

### 4.2 Trace Identity

Trace Identity 表示 Trace 的身份。

在 W3C Trace Context 兼容模型中：

- Trace ID 通常为 16 字节。
- Span ID 通常为 8 字节。

应保留规范化后的标识及原始输入信息。

### 4.3 Root Span

Root Span 表示 Trace 中没有 Parent Span 的根执行单元。

一个完整的 Trace 通常具有一个根 Span。

但部分分布式数据可能只包含局部片段，根 Span 可能缺失。

此时应将 Trace 标记为部分数据，而不是虚构根 Span。

### 4.4 Trace Completeness

建议状态：

- COMPLETE。
- PARTIAL。
- SAMPLED。
- TRUNCATED。
- INCONSISTENT。
- UNKNOWN。

Trace Completeness 表示当前已采集数据的完整程度。

采样策略和传输丢失都可能导致调用链不完整。

### 4.5 Trace Lifecycle

建议生命周期状态：

- ACTIVE。
- ENDED。
- PARTIAL。
- EXPIRED。
- UNKNOWN。

Trace 的结束时间可能晚于部分 Span 的结束时间。

不得将 Trace 的生命周期与某个单独 Span 的生命周期完全等同。

---

## 5. Span 本体

### 5.1 Span

Span 表示一次有开始和结束边界的逻辑工作单元。

建议属性：

| 属性 | 说明 |
|---|---|
| span_id | Span 唯一标识 |
| trace_id | 所属 Trace |
| parent_span_id | 父 Span |
| span_name | Span 名称 |
| span_kind | Span 类型 |
| start_time | 开始时间 |
| end_time | 结束时间 |
| duration | 持续时间 |
| status | 执行状态 |
| service_name | 服务名称 |
| service_instance_id | 服务实例 |
| resource_attributes | 资源属性 |
| span_attributes | Span 属性 |
| source | 数据来源 |

### 5.2 Span Identity

Span Identity 由 Trace Identity 和 Span Identity 共同确定。

建议使用：

`Span Identity = Trace ID + Span ID`

在跨系统导入时必须保留原始 Trace ID 和 Span ID。

### 5.3 Span Kind

建议分类：

| 类型 | 语义 |
|---|---|
| INTERNAL | 服务内部操作 |
| SERVER | 服务端请求处理 |
| CLIENT | 客户端外部调用 |
| PRODUCER | 消息生产 |
| CONSUMER | 消息消费 |
| UNKNOWN | 未知 |

Span Kind 表示操作在通信或执行模型中的角色，不表示性能等级。

### 5.4 Span Status

建议状态：

- UNSET。
- OK。
- ERROR。

必须保留原始状态值。

UNSET 不应自动解释为成功。

### 5.5 Span Lifecycle

建议生命周期：

- CREATED。
- STARTED。
- ENDED。
- ABANDONED。
- UNKNOWN。

实际采集数据可能缺少创建或结束事件。

### 5.6 Span Duration

Span Duration 表示 Span 的结束时间与开始时间之间的时间差。

\[
Duration = EndTime - StartTime
\]

Duration 是墙钟时间，不是 CPU Time。

对于异步操作，Span Duration 可能包括：

- CPU 执行。
- 网络等待。
- 锁等待。
- 队列等待。
- I/O 等待。
- 调度延迟。

不能将 Span Duration 直接视为方法 CPU 消耗。

---

## 6. Span Event 本体

### 6.1 Span Event

Span Event 表示 Span 执行期间发生的离散事件。

建议属性：

- event_id
- span_id
- event_name
- event_timestamp
- attributes
- source

典型事件：

- Exception。
- Retry。
- Cache Miss。
- Timeout。
- Message Received。
- Message Published。
- Custom Business Event。

### 6.2 Exception Event

Exception Event 表示与 Span 关联的异常事件。

建议属性：

- exception_type
- exception_message
- exception_stacktrace
- exception_timestamp
- exception_escaped

异常信息可能包含敏感数据，必须支持脱敏和访问控制。

### 6.3 Span Event 与 Span Attribute

Span Event 表示特定时刻发生的事件。

Span Attribute 表示 Span 的描述性属性。

两者不能混用。

### 6.4 Event Ordering

Span Event 应按照事件时间排序。

当多个事件时间相同或时间精度不足时，应保留原始顺序或来源顺序。

不能仅凭排序结果推断严格因果关系。

---

## 7. Span Context 本体

### 7.1 Span Context

Span Context 表示在执行过程中传播的追踪上下文。

核心属性：

- trace_id
- span_id
- trace_flags
- trace_state
- remote

### 7.2 Trace Flags

Trace Flags 表示追踪上下文中的标志信息。

例如：

- Sampled。
- 其他标准或扩展标志。

必须保留原始标志值。

### 7.3 Trace State

Trace State 表示与 Trace Context 关联的厂商或系统扩展状态。

建议作为有序键值数据保存。

不得将 Trace State 作为可信指令执行。

### 7.4 Remote Context

Remote Context 表示从外部系统接收的追踪上下文。

必须区分：

- Local Context。
- Remote Parent Context。
- Extracted Context。
- Injected Context。

### 7.5 Context Propagation

Context Propagation 表示在不同执行边界之间传递 Trace Context 的过程。

传播方式可能包括：

- HTTP Header。
- RPC Metadata。
- Message Header。
- Thread Local。
- Context Object。
- Framework-specific Context。

上下文传播失败时，应允许出现新的 Root Span 或无法关联的 Span。

### 7.6 Baggage

Baggage 表示在追踪上下文中传播的附加键值数据。

Baggage 不等于 Span Attribute。

必须支持：

- 键值大小限制。
- 传播范围控制。
- 敏感信息过滤。
- 访问策略。
- TTL 或生命周期限制。

不得默认传播密码、Token、个人身份信息等敏感内容。

---

## 8. Span Relationship 本体

### 8.1 Parent-Child Relationship

Parent-Child 表示 Span 之间的逻辑父子关系。

关系：

`Parent Span → HAS_CHILD → Child Span`

一个 Span 最多具有一个直接 Parent Span。

一个 Span 可以具有多个 Child Span。

### 8.2 Span Link

Span Link 表示两个 Span 之间存在关联，但不建立父子层级关系。

典型场景：

- 批量消息消费。
- 多个上游请求汇聚。
- 异步任务关联。
- 跨 Trace 业务关联。
- Fan-in / Fan-out。

建议属性：

- link_id
- source_span_id
- target_trace_id
- target_span_id
- link_attributes
- link_type

### 8.3 Relationship Type

建议类型：

- PARENT_CHILD。
- LINK。
- FOLLOWS_FROM。
- ASSOCIATED_WITH。
- UNKNOWN。

### 8.4 Parent Missing

父 Span 可能由于采样、数据丢失或跨系统传播失败而缺失。

应支持：

- PARENT_PRESENT。
- PARENT_MISSING。
- PARENT_REMOTE_UNAVAILABLE。
- PARENT_UNKNOWN。

不能因为 Parent Span 缺失就认定 Span 是真正的 Root Span。

### 8.5 跨 Trace 关系

部分异步业务会使用新的 Trace ID。

此时可以通过 Span Link 建立跨 Trace 关系。

不能为了形成完整树结构而强制修改原始 Trace ID。

---

## 9. Service 本体

### 9.1 Service

Service 表示执行某类业务或技术职责的逻辑服务。

建议属性：

- service_id
- service_name
- service_namespace
- service_version
- deployment_environment
- service_type

### 9.2 Service Instance

Service Instance 表示某个服务在具体部署环境中的运行实例。

建议属性：

- service_instance_id
- service_id
- host_id
- process_id
- runtime_id
- container_id
- instance_attributes

### 9.3 Service Identity

服务身份应区分：

- 逻辑服务。
- 服务实例。
- JVM 实例。
- 操作系统进程。
- 容器实例。

不能将 Service Name 直接作为 JVM Instance Identity。

### 9.4 Resource Attributes

Resource Attributes 表示产生遥测数据的资源描述信息。

例如：

- service.name。
- service.namespace。
- service.version。
- service.instance.id。
- deployment.environment.name。
- host.name。
- process.pid。
- telemetry.sdk.name。

应保留原始属性及规范化结果。

---

## 10. Operation 与 Endpoint 本体

### 10.1 Operation

Operation 表示 Span 所描述的操作。

例如：

- HTTP Request。
- Database Query。
- RPC Call。
- Message Processing。
- Cache Operation。
- Internal Method Operation。

### 10.2 Endpoint

Endpoint 表示服务交互的访问端点。

建议属性：

- endpoint_id
- protocol
- hostname
- port
- path
- operation
- service_reference

### 10.3 Operation Identity

Operation Identity 应考虑：

- Service。
- Operation Name。
- Protocol。
- Endpoint Type。
- Operation Version（可选）。

URL 中的动态参数应支持模板化，避免产生高基数指标。

### 10.4 HTTP 与 RPC

对于 HTTP 和 RPC，应支持：

- 请求方法。
- 路由模板。
- 状态码。
- 协议类型。
- 请求目标。
- 错误信息。

敏感请求头、查询参数和请求体默认不得无条件采集。

---

## 11. 异步执行本体

### 11.1 Async Operation

Async Operation 表示调用方发起操作后，执行在不同时间或不同执行主体中继续进行的工作。

常见场景：

- CompletableFuture。
- Executor。
- ForkJoinPool。
- Reactive Streams。
- 消息队列。
- 定时任务。
- 回调函数。

### 11.2 Async Context

Async Context 表示异步任务携带的追踪上下文。

它可能独立于线程本地上下文存在。

### 11.3 Context Handoff

Context Handoff 表示追踪上下文从一个执行主体转交到另一个执行主体。

建议属性：

- handoff_id
- source_thread_id
- target_thread_id
- source_span_id
- target_span_id
- handoff_time
- propagation_status

### 11.4 Thread Association

Span 可以关联一个或多个 Thread Observation。

建议关联类型：

- EXECUTED_ON。
- RESUMED_ON。
- CONTINUED_ON。
- SCHEDULED_ON。
- UNKNOWN_ASSOCIATION。

关联必须有可靠观测证据。

### 11.5 虚拟线程关联

Span 与 Virtual Thread 的关联应优先使用逻辑线程身份。

Carrier Thread 仅表示某一时刻的执行承载者。

不能将 Carrier Thread 生命周期内的全部 Span 都归属给某个虚拟线程。

### 11.6 异步父子关系

异步任务可能在父 Span 结束后继续运行。

因此：

- Child Span 的开始时间可能晚于 Parent Span 的结束时间。
- Parent-Child 不要求严格时间包含关系。
- 时间重叠不是建立父子关系的必要条件。

---

## 12. 消息与事件驱动调用链本体

### 12.1 Message Operation

Message Operation 表示消息生产、传递和消费过程中的操作。

### 12.2 Message Producer

Producer 表示消息生产方。

### 12.3 Message Consumer

Consumer 表示消息消费方。

### 12.4 Message Identity

建议属性：

- message_id
- message_system
- destination
- partition
- offset
- correlation_id

### 12.5 Message Trace Relationship

消息生产和消费可能：

1. 使用相同 Trace 上下文继续追踪。
2. 创建新的 Trace，并通过 Span Link 关联。
3. 因传播失败而无法关联。

必须保留真实传播结果。

### 12.6 Batch Processing

批量消息处理可能涉及多个消息上下文。

不能简单将一个 Consumer Span 视为单条消息的完整处理记录。

应支持一个 Span 关联多个 Message Identity。

---

## 13. Sampling 本体

### 13.1 Sampling

Sampling 表示按照一定策略决定是否记录或导出追踪数据的过程。

### 13.2 Sampling Decision

建议状态：

- RECORD_AND_SAMPLE。
- RECORD_ONLY。
- DROP。
- UNKNOWN。

必须保留原始决策语义。

### 13.3 Sampling Strategy

建议分类：

- ALWAYS_ON。
- ALWAYS_OFF。
- TRACE_ID_RATIO。
- PARENT_BASED。
- RATE_LIMITING。
- TAIL_BASED。
- CUSTOM。

### 13.4 Head Sampling

Head Sampling 在 Trace 执行早期决定是否采样。

可能无法根据最终错误状态或执行耗时进行决策。

### 13.5 Tail Sampling

Tail Sampling 根据 Trace 完成后的数据特征决定是否保留。

例如：

- 高延迟。
- 错误请求。
- 特定服务。
- 特定业务属性。

### 13.6 Sampling Metadata

必须记录：

- sampling_strategy
- sampling_probability
- sampling_decision
- sampling_source
- sampling_time
- sampling_policy_version

### 13.7 Sampling Completeness

采样导致的缺失 Span 必须与数据传输丢失区分。

不得将不完整 Trace 的总 Span 数当作真实调用总数。

---

## 14. 调用拓扑本体

### 14.1 Service Dependency

Service Dependency 表示服务之间存在调用或消息交互关系。

建议属性：

- dependency_id
- source_service_id
- target_service_id
- protocol
- operation
- observed_count
- observation_window
- evidence_source

### 14.2 Call Graph

Call Graph 表示根据 Trace/Span 数据构建的调用关系图。

节点可以包括：

- Service。
- Service Instance。
- Operation。
- Endpoint。
- Span。

边可以表示：

- Parent-Child。
- Client-Server。
- Producer-Consumer。
- Service Dependency。
- Async Link。

### 14.3 Service Map

Service Map 表示在特定时间窗口内观察到的服务依赖拓扑。

必须标记：

- 时间窗口。
- 数据来源。
- 采样策略。
- 数据完整性。
- 聚合规则。

### 14.4 拓扑变化

服务依赖关系可能随部署和业务流量变化。

因此 Service Map 应支持版本或时间窗口。

不能将某一时间窗口的拓扑视为永久架构事实。

---

## 15. Trace 性能指标本体

### 15.1 Latency

Latency 表示请求或操作从开始到结束经过的墙钟时间。

### 15.2 Error Rate

Error Rate 表示指定统计范围内错误操作所占比例。

必须说明统计单位：

- Trace。
- Span。
- Request。
- Operation。

### 15.3 Throughput

Throughput 表示单位时间内完成的请求或操作数量。

必须说明计算范围和采样修正方法。

### 15.4 Percentile

支持：

- P50。
- P90。
- P95。
- P99。
- P99.9。

必须保留统计样本量和统计窗口。

### 15.5 Critical Path

Critical Path 表示影响 Trace 总完成时间的关键执行路径。

不能简单把最长 Span 认定为 Critical Path。

并行执行、异步等待和跨服务时间偏差都可能影响路径计算。

### 15.6 Span Self Time

Span Self Time 表示 Span 持续时间中未被其直接子 Span 时间区间覆盖的部分。

该指标是基于时间区间的派生指标，不等于 CPU Self Time。

当 Child Span 并行、重叠或存在缺失时，必须明确计算规则。

### 15.7 Trace Timing

Trace Timing 应至少支持：

- End-to-End Duration。
- Span Duration。
- Queue Delay（可观测时）。
- Network Delay（仅在有可靠测量依据时）。
- Span Self Time。
- Critical Path Duration。

不能将两个服务 Span 的时间差直接当作网络传输时间。

---

## 16. Trace 与 JVM 性能领域关联

### 16.1 Trace 与 JVM Instance

Span 可以关联产生该 Span 的 JVM Instance。

建议关系：

`Span → EXECUTED_IN → JVM Instance`

必须保留：

- Service Instance。
- Process Identity。
- JVM Instance Identity。
- 关联时间范围。
- 关联来源。

### 16.2 Trace 与 Thread

Span 可以关联 Thread Observation。

关系：

`Span → EXECUTED_ON → Thread`

该关系支持多线程和异步切换。

### 16.3 Trace 与 Method

Span 可以关联一个或多个 Method。

关系：

`Span → INVOLVES → Method`

需要区分：

- Span 入口方法。
- Span 内部方法。
- Span 退出方法。
- 仅通过采样观测到的方法。

### 16.4 Trace 与 CPU Profile

可以通过以下维度建立关联：

- JVM Instance。
- Thread Identity。
- 时间窗口。
- Span Context。
- Profile Sample。

关联结果必须标记：

- EXACT_CONTEXT。
- THREAD_TIME_CORRELATED。
- TIME_ONLY。
- AMBIGUOUS。
- UNAVAILABLE。

### 16.5 Trace 与 GC

可以关联 Span 执行期间发生的 GC 事件。

但时间重叠只能说明可能受到影响。

不能仅凭 GC 与 Span 时间重叠就断言 GC 是请求延迟的根因。

### 16.6 Trace 与 Lock

Span 可以关联锁等待事件。

必须区分：

- Span 执行期间发生锁等待。
- Span 入口方法持有锁。
- Span 内部方法触发锁竞争。
- 仅存在时间重叠。

### 16.7 Trace 与 JVM 内部事件

可关联：

- Safepoint。
- VM Operation。
- JIT Compilation。
- Deoptimization。
- Class Loading。
- Thread Scheduling。

关联结果应保留时间精度和证据来源。

---

## 17. 领域关系定义

| 主体 | 关系 | 客体 | 基数 | 说明 |
|---|---|---|---|---|
| Trace | CONTAINS | Span | 1:N | Trace 包含 Span |
| Trace | HAS_ROOT | Root Span | 1:0..1 | 根 Span |
| Span | HAS_PARENT | Span | N:0..1 | 父 Span |
| Span | HAS_CHILD | Span | 1:N | 子 Span |
| Span | HAS_EVENT | Span Event | 1:N | 事件 |
| Span | HAS_LINK | Span Link | 1:N | 关联 |
| Span | HAS_CONTEXT | Span Context | 1:1 | 上下文 |
| Span | EXECUTES_IN | Service Instance | N:0..1 | 服务实例 |
| Service Instance | INSTANCE_OF | Service | N:1 | 服务归属 |
| Span | EXECUTED_ON | Thread | N:N | 线程执行 |
| Span | EXECUTED_IN | JVM Instance | N:0..1 | JVM 归属 |
| Span | INVOLVES | Method | N:N | 方法关联 |
| Span | CORRELATED_WITH | Profile Sample | N:N | Profile 关联 |
| Span | CORRELATED_WITH | GC Event | N:N | GC 关联 |
| Span | CORRELATED_WITH | Lock Contention | N:N | 锁竞争关联 |
| Service | DEPENDS_ON | Service | N:N | 服务依赖 |
| Span | PRODUCES | Message | 0..N | 消息生产 |
| Span | CONSUMES | Message | 0..N | 消息消费 |

所有关系应支持：

- relation_id
- source_id
- target_id
- relationship_type
- valid_from
- valid_to
- evidence_source
- confidence
- provenance

---

## 18. Rust 类型体系映射建议

### 18.1 标识类型

```rust
struct TraceId(String);
struct SpanId(String);
struct SpanEventId(String);
struct SpanLinkId(String);
struct ServiceId(String);
struct ServiceInstanceId(String);
struct MessageId(String);
```

### 18.2 Trace

```rust
struct Trace {
    id: TraceId,
    root_span_id: Option<SpanId>,
    lifecycle_state: TraceLifecycleState,
    completeness: TraceCompleteness,
    sampling_state: SamplingState,
    start_time: Option<Timestamp>,
    end_time: Option<Timestamp>,
}

enum TraceLifecycleState {
    Active,
    Ended,
    Partial,
    Expired,
    Unknown,
}

enum TraceCompleteness {
    Complete,
    Partial,
    Sampled,
    Truncated,
    Inconsistent,
    Unknown,
}
```

### 18.3 Span

```rust
struct Span {
    id: SpanId,
    trace_id: TraceId,
    parent_span_id: Option<SpanId>,
    name: String,
    kind: SpanKind,
    start_time: Timestamp,
    end_time: Option<Timestamp>,
    status: SpanStatus,
    service_instance_id: Option<ServiceInstanceId>,
    attributes: Vec<SpanAttribute>,
}

enum SpanKind {
    Internal,
    Server,
    Client,
    Producer,
    Consumer,
    Unknown,
}

enum SpanStatus {
    Unset,
    Ok,
    Error,
    Unknown,
}
```

### 18.4 Span Context

```rust
struct SpanContext {
    trace_id: TraceId,
    span_id: SpanId,
    trace_flags: u8,
    trace_state: Option<String>,
    remote: bool,
}
```

### 18.5 Span Link

```rust
struct SpanLink {
    source_span_id: SpanId,
    target_trace_id: TraceId,
    target_span_id: SpanId,
    attributes: Vec<SpanAttribute>,
}
```

### 18.6 Thread Association

```rust
struct SpanThreadAssociation {
    span_id: SpanId,
    thread_id: String,
    association_type: ThreadAssociationType,
    start_time: Timestamp,
    end_time: Option<Timestamp>,
    confidence: Option<f64>,
}

enum ThreadAssociationType {
    ExecutedOn,
    ResumedOn,
    ContinuedOn,
    ScheduledOn,
    Unknown,
}
```

### 18.7 类型设计约束

1. Trace 与 Span 必须独立建模。
2. Parent Span 必须允许缺失。
3. Span Link 必须支持跨 Trace。
4. Span Context 必须保留远端上下文属性。
5. Span 与 Thread 必须允许多对多时间关联。
6. 所有时间字段应使用统一时间类型。
7. 原始属性必须支持保留，不能只保留归一化字段。

---

## 19. SQLite 存储映射建议

建议表：

| 表 | 用途 |
|---|---|
| trace | Trace 主体 |
| span | Span 主体 |
| span_event | Span 事件 |
| span_link | Span 关联 |
| span_context | 上下文 |
| span_attribute | Span 属性 |
| span_resource_attribute | 资源属性 |
| service | 逻辑服务 |
| service_instance | 服务实例 |
| service_dependency | 服务依赖 |
| operation | 操作 |
| endpoint | 服务端点 |
| message | 消息实体 |
| message_span_mapping | 消息与 Span 关联 |
| sampling_decision | 采样决策 |
| trace_thread_mapping | Trace 与线程映射 |
| span_method_mapping | Span 与方法映射 |
| span_profile_mapping | Span 与 Profile 映射 |
| span_runtime_mapping | Span 与 JVM 映射 |

存储原则：

- Trace 与 Span 分离。
- Span Event 独立存储。
- Span Attribute 支持高基数和可选字段。
- Trace 与 Span 支持按时间窗口索引。
- Trace ID 和 Span ID 建立组合索引。
- 保留 OTLP 原始数据或可重放数据资产。
- 关系映射应支持时间范围。
- 大规模 Trace 数据应支持分区、归档和过期清理。

---

## 20. 数据质量与一致性约束

### 20.1 身份约束

1. Span 必须具有 Trace Identity。
2. Span ID 在 Trace 作用域内必须唯一。
3. Parent Span 必须属于同一个 Trace，除非原始数据存在明确的跨 Trace 扩展关系。
4. 跨 Trace 关联应通过 Span Link 表达。
5. Service Name 不能作为 Service Instance Identity。

### 20.2 时间约束

1. Span End Time 不得早于 Start Time。
2. Span Duration 必须记录计算方式。
3. Parent-Child 不要求严格时间包含。
4. 时间重叠不能单独证明父子关系。
5. 跨机器时钟偏差必须保留不确定性。

### 20.3 采样约束

1. 采样决策必须保留来源。
2. 不完整 Trace 必须标记。
3. 缺少 Child Span 不能直接认定不存在下游调用。
4. 采样数据不得直接作为精确请求总量。

### 20.4 关联约束

1. Thread 关联必须具有时间依据。
2. Carrier Thread 不等于 Virtual Thread。
3. Span Duration 不等于 CPU Time。
4. Profile 关联必须保留关联方式。
5. GC 与 Span 时间重叠不等于 GC 根因。

### 20.5 数据保护约束

1. Trace 属性支持敏感信息过滤。
2. Baggage 支持传播策略。
3. Exception Message 支持脱敏。
4. 原始请求信息必须受到访问控制。
5. 高基数属性必须具有存储和查询限制。

---

## 21. 与其他 JPA 规范的边界

| 规范 | 职责 |
|---|---|
| JPA-02-001 | 顶层领域本体 |
| JPA-02-002 | JVM 实例与运行环境 |
| JPA-02-003 | CPU 与 Profile |
| JPA-02-004 | 内存与对象引用 |
| JPA-02-005 | GC 事件 |
| JPA-02-006 | 线程与锁 |
| JPA-02-007 | 类与方法 |
| JPA-02-009 | JVM 内部事件 |
| JPA-02-010 | 性能诊断与证据 |
| JPA-02-011 | 时间与关联语义 |
| JPA-02-012 | 统一性能数据模型 |
| JPA-03-009 | OpenTelemetry 集成 |

---

## 22. 验收标准

### 22.1 Trace 与 Span

- [ ] 支持 Trace Identity。
- [ ] 支持 Span Identity。
- [ ] 支持 Root Span。
- [ ] 支持 Parent-Child。
- [ ] 支持 Span Link。
- [ ] 支持 Trace Completeness。
- [ ] 支持 Span Event。

### 22.2 上下文传播

- [ ] 支持 Span Context。
- [ ] 支持 W3C Trace Context。
- [ ] 支持 Remote Context。
- [ ] 支持 Baggage。
- [ ] 支持上下文传播失败表达。
- [ ] 支持跨 Trace 关联。

### 22.3 服务拓扑

- [ ] 支持 Service。
- [ ] 支持 Service Instance。
- [ ] 支持 Service Dependency。
- [ ] 支持 Service Map。
- [ ] 支持 Operation 和 Endpoint。
- [ ] 支持消息生产与消费关联。

### 22.4 性能关联

- [ ] 支持 Span 与 JVM Instance 关联。
- [ ] 支持 Span 与 Thread 关联。
- [ ] 支持 Span 与 Virtual Thread 关联。
- [ ] 支持 Span 与 Method 关联。
- [ ] 支持 Span 与 CPU Profile 关联。
- [ ] 支持 Span 与 GC Event 关联。
- [ ] 支持 Span 与 Lock Contention 关联。
- [ ] 支持关联证据、来源和置信度。

### 22.5 数据质量

- [ ] 支持采样元数据。
- [ ] 支持不完整 Trace。
- [ ] 支持跨机器时间不确定性。
- [ ] 支持属性脱敏。
- [ ] 支持原始数据追溯。
- [ ] 支持大规模数据归档和清理。

---

## 23. 规范结论

JPA-02-008 建立分布式 Trace 与 Span 的统一领域本体。

本规范确立以下核心约束：

1. Trace 与 Span 必须分离建模。
2. Span Identity 必须具有 Trace 作用域。
3. Parent-Child 与 Span Link 必须分离。
4. Span Duration 是墙钟时间，不是 CPU Time。
5. 异步 Span 可以跨线程、跨进程和跨服务执行。
6. 虚拟线程与 Carrier Thread 必须区分。
7. Trace 采样和数据完整性必须显式表达。
8. 时间重叠不代表因果关系。
9. Span 与 Profile、GC、Lock、Method 的关联必须保留证据和置信度。
10. Trace 数据中的敏感属性必须具备治理机制。

**本规范为分布式调用链分析、服务拓扑分析、请求延迟诊断及 Trace 与 JVM 性能数据的跨域关联建立统一语义基础。**