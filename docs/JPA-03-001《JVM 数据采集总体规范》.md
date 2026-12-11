# JPA-03-001《JVM 数据采集总体规范》

**文档编号**：JPA-03-001  
**文档名称**：JVM 数据采集总体规范  
**版本**：V1.0  
**状态**：初稿  
**所属系列**：JPA-03 采集与集成架构

---

## 1. 编写目的

本规范定义 Java/JVM 性能分析平台的数据采集总体架构，统一不同采集技术、采集器、采集任务和采集数据的管理方式。

平台需要从 JVM、操作系统、应用运行环境及外部可观测性系统中获取性能数据。

不同数据源具有不同的访问机制和采集特征：

- JMX：通过管理接口获取 JVM 指标和运行状态。
- JFR：获取 JVM 内部事件和运行时行为。
- Attach API：连接运行中的 JVM，执行受控诊断操作。
- JVMTI：通过 JVM Tool Interface 获取更底层的运行时信息。
- Java Agent：通过 Instrumentation API 实现应用级运行时观测。
- CPU Profiler：采集 CPU、Wall-clock 等性能样本。
- HPROF：获取堆快照。
- GC Log：获取垃圾回收日志。
- OpenTelemetry：接入 Trace、Metric 和 Log。
- OS Collector：获取进程、线程、CPU、内存及系统资源信息。

如果不同采集器各自独立实现，将导致：

1. 采集任务生命周期不一致。
2. 资源开销无法统一控制。
3. 数据来源无法统一追溯。
4. 采集器无法统一注册、发现和管理。
5. 在线采集与离线导入缺乏统一接口。
6. 数据质量和错误处理不一致。
7. 多采集器之间无法建立可靠关联。
8. 采集能力无法被 CLI、Desktop 和 Agent Skill 统一调用。

因此，需要建立统一的 JVM 数据采集架构。

## 2. 建设目标

### 2.1 总体目标

建立统一、可扩展、可控、安全、可审计的数据采集体系。

### 2.2 具体目标

- 统一采集架构分层。
- 统一 Collector 抽象。
- 统一数据源管理。
- 统一 JVM 实例发现与身份绑定。
- 统一采集任务生命周期。
- 统一采集配置和资源预算。
- 统一采集数据接入契约。
- 统一在线、离线和持续采集模式。
- 统一采集器能力发现。
- 统一错误处理和降级策略。
- 统一采集审计和安全控制。
- 统一采集结果与 JPA-02 数据模型的映射。

### 2.3 非目标

本规范不负责：

- 具体 JMX 指标定义。
- JFR 事件解析细节。
- Attach 命令和操作细节。
- JVMTI 回调实现。
- CPU Profiler 内部实现。
- HPROF 文件解析算法。
- GC Log 格式解析。
- OpenTelemetry 协议字段映射。
- 具体 Rust 模块代码实现。

上述内容分别由 JPA-03-002～010 定义。

---

## 3. 采集架构设计原则

### 3.1 统一管理，独立实现

所有采集器必须遵循统一的生命周期、能力描述、任务配置、状态报告和结果输出契约。

但不同采集器可以采用完全不同的底层实现。

不能为了统一接口而牺牲采集技术自身的语义。

### 3.2 采集与分析分离

Collector 负责数据获取，不负责完整的性能分析和根因推理。

数据采集、数据解析、数据标准化和分析引擎应保持独立。

### 3.3 原始数据优先保留

采集器应尽可能保留原始数据或原始记录。

不得只保留转换后的摘要而丢失关键来源信息。

### 3.4 能力声明驱动

采集能力由 Collector Capability 描述。

不能假设所有 JVM、JDK、操作系统和采集器均支持相同功能。

### 3.5 资源预算优先

采集任务必须具有资源预算。

高开销采集操作必须经过授权和风险评估。

### 3.6 默认只读

默认采集行为不得改变目标 JVM 的业务行为。

动态插桩、运行时参数修改、强制 GC 等操作必须作为独立的受控诊断动作。

### 3.7 在线与离线统一

在线采集和离线文件导入共享统一的数据模型和后续解析流程。

但两者的执行能力、权限和生命周期不能混为一谈。

### 3.8 失败可恢复

采集任务必须支持明确的失败状态、错误信息、部分结果和恢复策略。

### 3.9 可观测性

采集器自身必须具备状态、性能和资源开销监控能力。

---

## 4. 数据采集总体架构

### 4.1 总体分层

采集架构分为八层：

| 层级 | 名称 | 职责 |
|---|---|---|
| L1 | Collection API | 统一采集入口 |
| L2 | Collection Orchestrator | 任务编排和调度 |
| L3 | Collector Registry | 采集器注册与能力发现 |
| L4 | Collector Adapter | 具体采集技术适配 |
| L5 | Source Access | JVM、OS、文件和外部系统访问 |
| L6 | Raw Data Ingestion | 原始数据接入 |
| L7 | Normalization Pipeline | 解析、标准化和质量检查 |
| L8 | Storage Integration | 数据存储和索引 |

### 4.2 架构图

```mermaid
flowchart TB
    A[Desktop / CLI / Agent Skill] --> B[Collection API]
    B --> C[Collection Orchestrator]
    C --> D[Collector Registry]
    D --> E[Collector Adapter]

    E --> F1[JMX Collector]
    E --> F2[JFR Collector]
    E --> F3[Attach Collector]
    E --> F4[JVMTI Collector]
    E --> F5[CPU Profiler Collector]
    E --> F6[HPROF Collector]
    E --> F7[GC Log Collector]
    E --> F8[OTel Collector]
    E --> F9[OS Collector]

    F1 --> G[Source Access]
    F2 --> G
    F3 --> G
    F4 --> G
    F5 --> G
    F6 --> G
    F7 --> G
    F8 --> G
    F9 --> G

    G --> H[Raw Data Ingestion]
    H --> I[Normalization Pipeline]
    I --> J[Unified Data Model]
    J --> K[Storage]
    K --> L[Analysis Engine]
```

### 4.3 架构约束

1. 上层应用不得直接依赖具体采集器实现。
2. 采集器不得直接调用业务分析引擎。
3. 采集器输出必须经过统一数据接入管道。
4. 原始数据和标准化数据必须分别管理。
5. 采集任务编排不能取代具体采集器的内部执行逻辑。
6. 所有采集操作必须能够追溯到任务和请求来源。

---

## 5. 数据采集模式

### 5.1 Online Collection

Online Collection 表示直接连接运行中的 JVM 或运行环境进行采集。

适用：

- JMX。
- JFR。
- Attach。
- JVMTI。
- CPU Profiler。
- OS Metrics。
- 在线线程诊断。

### 5.2 Offline Import

Offline Import 表示导入已经存在的数据文件。

适用：

- JFR 文件。
- HPROF 文件。
- GC Log。
- Thread Dump。
- Profile 文件。
- 外部 Trace 数据。
- 应用日志。

### 5.3 Continuous Collection

Continuous Collection 表示持续运行的采集任务。

例如：

- JVM Metrics 持续采集。
- JFR 持续录制。
- CPU Profile 持续采样。
- OTLP 数据持续接收。
- GC Log 持续读取。

### 5.4 Scheduled Collection

Scheduled Collection 表示按计划执行的采集任务。

例如：

- 每隔 30 秒采集 JVM 指标。
- 每隔 5 分钟获取线程快照。
- 每天执行一次低开销诊断。

### 5.5 On-demand Collection

On-demand Collection 表示由用户或 Agent 按需发起的采集。

例如：

- 获取 Thread Dump。
- 启动短时间 CPU Profile。
- 获取 Heap Dump。
- 执行指定时间窗口的 JFR 录制。

### 5.6 Event-triggered Collection

Event-triggered Collection 表示由某个事件或条件触发采集。

例如：

- CPU 使用率持续超过阈值。
- GC Pause 超过设定阈值。
- 请求 P99 持续恶化。
- 线程数量异常增长。

自动触发的高开销采集必须遵循预先授权的策略和资源预算。

### 5.7 Collection Mode 对比

| 模式 | 持续性 | 触发方式 | 主要用途 |
|---|---|---|---|
| Online | 可持续 | 直接连接 | 实时运行时数据 |
| Offline | 一次性或批量 | 用户导入 | 历史数据分析 |
| Continuous | 持续 | 长期运行 | 持续观测 |
| Scheduled | 周期性 | 时间调度 | 定期监控 |
| On-demand | 按需 | 用户或 Agent | 即时诊断 |
| Event-triggered | 条件驱动 | 规则引擎 | 异常捕获 |

一个采集任务可以组合多个模式属性，但必须明确其实际执行策略。

---

## 6. Collector 抽象模型

### 6.1 Collector

Collector 表示实现特定数据采集能力的组件。

每个 Collector 必须声明：

- Collector ID。
- Collector Name。
- Collector Version。
- Supported Data Types。
- Supported JVM Versions。
- Supported Operating Systems。
- Required Permissions。
- Runtime Dependencies。
- Resource Characteristics。
- Capability Set。

### 6.2 Collector Category

采集器分为：

| 分类 | 说明 |
|---|---|
| JVM Management Collector | JVM 管理接口 |
| JVM Event Collector | JVM 事件 |
| JVM Profiling Collector | 性能采样 |
| JVM Memory Collector | 内存快照 |
| JVM Diagnostic Collector | 运行时诊断 |
| Application Telemetry Collector | 应用可观测性 |
| OS Collector | 操作系统 |
| File Import Collector | 文件导入 |

### 6.3 Collector Capability

采集器必须声明具体能力。

例如：

```text
jvm.metrics
jvm.gc.events
jvm.thread.dump
jvm.class.loading
jvm.jit.events
jvm.cpu.profile
jvm.wallclock.profile
jvm.allocation.profile
jvm.heap.dump
jvm.jfr.recording
jvm.runtime.attach
application.trace
os.cpu.metrics
os.memory.metrics
```

能力标识必须稳定，并支持版本演进。

### 6.4 Capability Metadata

建议属性：

- capability_id
- capability_version
- description
- supported_jvm_versions
- supported_jdk_vendors
- supported_os
- required_permissions
- resource_level
- availability
- limitations

### 6.5 Collector Lifecycle

Collector 生命周期：

```mermaid
stateDiagram-v2
    [*] --> Discovered
    Discovered --> Registered
    Registered --> Ready
    Ready --> Running
    Running --> Ready
    Running --> Degraded
    Degraded --> Ready
    Ready --> Unavailable
    Registered --> Disabled
    Unavailable --> Ready
    Disabled --> Registered
```

### 6.6 Collector 状态

- DISCOVERED。
- REGISTERED。
- INITIALIZING。
- READY。
- RUNNING。
- DEGRADED。
- UNAVAILABLE。
- DISABLED。
- FAILED。

Collector 状态与 Collection Task 状态必须分离。

### 6.7 Collector 隔离

高风险或不稳定采集器可以运行在独立子进程中。

是否采用进程隔离，应根据：

- 崩溃风险。
- 原生依赖。
- 采集开销。
- 权限要求。
- 跨平台兼容性。

进行评估。

---

## 7. Collection Task 统一模型

### 7.1 Collection Task

Collection Task 表示一次采集任务。

建议属性：

| 属性 | 说明 |
|---|---|
| task_id | 任务标识 |
| task_type | 任务类型 |
| collector_id | 采集器 |
| runtime_context | 目标运行上下文 |
| collection_mode | 采集模式 |
| configuration | 采集配置 |
| resource_budget | 资源预算 |
| authorization | 授权信息 |
| requested_at | 请求时间 |
| requested_by | 发起者 |
| status | 任务状态 |

### 7.2 Collection Task Type

包括：

- METRIC_COLLECTION。
- EVENT_COLLECTION。
- PROFILE_COLLECTION。
- SNAPSHOT_COLLECTION。
- LOG_COLLECTION。
- TRACE_COLLECTION。
- FILE_IMPORT。
- RUNTIME_DIAGNOSTIC。

### 7.3 Task State

```mermaid
stateDiagram-v2
    [*] --> CREATED
    CREATED --> VALIDATING
    VALIDATING --> WAITING_AUTHORIZATION
    VALIDATING --> REJECTED
    WAITING_AUTHORIZATION --> QUEUED
    WAITING_AUTHORIZATION --> CANCELLED
    QUEUED --> RUNNING
    RUNNING --> PARTIAL
    RUNNING --> COMPLETED
    RUNNING --> FAILED
    RUNNING --> CANCELLED
    RUNNING --> TIMED_OUT
    PARTIAL --> COMPLETED
    PARTIAL --> FAILED
    COMPLETED --> [*]
    FAILED --> [*]
    REJECTED --> [*]
    CANCELLED --> [*]
    TIMED_OUT --> [*]
```

### 7.4 状态定义

| 状态 | 说明 |
|---|---|
| CREATED | 已创建 |
| VALIDATING | 配置和能力校验 |
| WAITING_AUTHORIZATION | 等待授权 |
| QUEUED | 等待执行 |
| RUNNING | 正在执行 |
| PARTIAL | 部分完成 |
| COMPLETED | 完成 |
| FAILED | 失败 |
| REJECTED | 被拒绝 |
| CANCELLED | 已取消 |
| TIMED_OUT | 超时 |

### 7.5 Task Result

采集任务必须返回结构化结果：

- Task ID。
- Final Status。
- Collected Data References。
- Collection Time Range。
- Data Volume。
- Quality Report。
- Warnings。
- Errors。
- Resource Usage。
- Collector Version。

### 7.6 Partial Result

部分采集失败时，允许保留已经获取的数据。

必须明确：

- 已完成的采集内容。
- 未完成的采集内容。
- 数据缺失范围。
- 失败原因。
- 数据是否可用于分析。

---

## 8. JVM 目标发现与身份绑定

### 8.1 Target Discovery

Target Discovery 负责发现可采集的 JVM 目标。

发现来源：

- 本地进程列表。
- Attach Provider。
- JMX Endpoint。
- 用户指定 PID。
- 用户指定远程地址。
- 容器或远程代理。
- 已导入数据文件中的 JVM 元信息。

### 8.2 Target Descriptor

目标描述应包括：

- PID。
- Process Start Time。
- JVM Vendor。
- JVM Version。
- Java Home。
- Main Class。
- JVM Arguments。
- Runtime State。
- Host Identity。
- Container Identity。

### 8.3 JVM Identity Resolution

必须按照 JPA-02-002 的 JVMInstance 身份模型建立关联。

PID 不得作为永久身份。

至少应考虑：

- PID。
- Process Start Time。
- JVM Startup Time。
- JVM Runtime Identity。
- Host Identity。
- Container Identity。

### 8.4 Target Status

- DISCOVERED。
- ACCESSIBLE。
- INACCESSIBLE。
- RUNNING。
- TERMINATED。
- UNKNOWN。

无法连接不代表 JVM 已退出。

### 8.5 Target Binding

Collection Task 必须绑定目标身份。

任务执行过程中如果目标 JVM 发生重启，应中止或重新确认身份，不得自动将原任务切换到新 JVM。

---

## 9. Collection Configuration

### 9.1 Configuration

采集配置由通用配置和采集器专属配置组成。

### 9.2 Common Configuration

统一字段：

- target_reference
- collection_mode
- start_time
- duration
- interval
- output_format
- storage_policy
- timeout
- resource_budget
- authorization_reference

### 9.3 Collector-specific Configuration

具体采集器可以扩展：

- JMX ObjectName。
- JFR Event Settings。
- CPU Profile Mode。
- HPROF Options。
- GC Log Source。
- OTLP Endpoint。
- Sampling Configuration。

### 9.4 Configuration Validation

配置校验分为：

1. 结构校验。
2. 目标兼容性校验。
3. 能力支持校验。
4. 权限校验。
5. 资源预算校验。
6. 风险等级校验。
7. 参数依赖校验。

### 9.5 Configuration Version

所有采集配置必须具有版本号。

任务执行时应保存配置快照，确保历史任务可以重现。

---

## 10. Resource Budget 与采集开销

### 10.1 Resource Budget

每个采集任务必须具有资源预算。

建议预算维度：

| 资源 | 预算内容 |
|---|---|
| CPU | CPU 使用上限或影响等级 |
| Memory | 最大内存占用 |
| Disk | 最大输出文件大小 |
| Network | 最大传输速率或流量 |
| Duration | 最大持续时间 |
| Event Rate | 最大事件速率 |
| Sampling | 采样频率 |
| Data Volume | 最大数据量 |

### 10.2 Overhead Level

采集操作分级：

| 等级 | 名称 | 示例 |
|---|---|---|
| O0 | Minimal | 低频 JMX 指标 |
| O1 | Low | 常规 JFR 事件 |
| O2 | Moderate | 短时间 CPU Profiling |
| O3 | High | 高频方法追踪 |
| O4 | Critical | Heap Dump、强干预诊断 |

开销等级是风险分类，不代表所有环境下的固定资源消耗。

### 10.3 Resource Protection

必须支持：

- 最大持续时间。
- 最大输出文件大小。
- 最大内存占用。
- 采集频率限制。
- 事件速率限制。
- 并发任务限制。
- 自动停止策略。
- 用户取消。

### 10.4 Adaptive Sampling

允许根据资源预算动态调整采样频率。

调整时必须记录：

- 原始采样频率。
- 调整后的采样频率。
- 调整原因。
- 生效时间。
- 对数据可比性的影响。

不得在结果中隐藏采样策略变化。

### 10.5 Overhead Measurement

采集器应尽可能提供：

- Collector CPU Usage。
- Collector Memory Usage。
- Collection Latency。
- Output Throughput。
- Dropped Data。
- Target JVM Impact Estimate。

采集器自身资源消耗与目标 JVM 资源消耗必须分开统计。

---

## 11. 统一数据接入契约

### 11.1 Raw Data

Raw Data 表示采集器获取的原始数据。

### 11.2 Collection Artifact

Collection Artifact 表示采集任务生成的文件或数据资产。

### 11.3 Ingestion Record

Ingestion Record 表示进入平台接入管道的数据记录。

### 11.4 Unified Envelope

所有采集器输出必须能够包装为统一数据封装。

建议字段：

```json
{
  "schema_version": "1.0.0",
  "collection_task_id": "task-id",
  "collector_id": "collector-id",
  "source_id": "source-id",
  "runtime_context": {},
  "data_type": "JVM_EVENT",
  "raw_reference": {},
  "temporal_context": {},
  "provenance": {},
  "quality": {},
  "metadata": {}
}
```

上述结构是逻辑契约示例，不代表所有数据必须以 JSON 存储。

### 11.5 Raw Data Reference

大型数据必须通过引用传递：

- File Reference。
- Segment Reference。
- Object Reference。
- Stream Reference。

避免在统一控制接口中传递大型二进制数据。

### 11.6 Data Ingestion

数据接入流程：

1. 接收采集器输出。
2. 验证任务身份。
3. 验证来源身份。
4. 持久化原始数据。
5. 建立数据资产索引。
6. 执行解析。
7. 执行身份映射。
8. 执行时间标准化。
9. 执行语义标准化。
10. 执行质量评估。
11. 输出统一数据模型对象。

### 11.7 数据接入失败

必须区分：

- Acquisition Failure。
- Transport Failure。
- Storage Failure。
- Parsing Failure。
- Normalization Failure。
- Identity Resolution Failure。
- Quality Assessment Failure。

采集成功不代表解析成功。

---

## 12. 采集器组合与协同

### 12.1 Composite Collection

一次诊断任务可以组合多个采集器。

例如 CPU 性能问题诊断：

- JMX：CPU 和线程指标。
- JFR：JVM 事件。
- CPU Profiler：热点调用栈。
- OS Collector：进程 CPU。
- OTLP：请求延迟和调用链。

### 12.2 Collection Group

Collection Group 表示一组具有共同目标和分析目的的采集任务。

属性：

- group_id
- objective
- target_reference
- task_references
- shared_time_window
- shared_resource_budget
- coordination_policy

### 12.3 Coordination

组合采集必须考虑：

- 启动时间。
- 结束时间。
- 时间同步。
- 资源竞争。
- 采集器兼容性。
- 数据关联能力。
- 用户授权。

### 12.4 不允许的假设

- 多个采集器启动时间相同，不代表时钟完全同步。
- 多个采集器采集同一个 JVM，不代表线程 ID 可直接对应。
- 多个采集器输出同一事件，不代表事件可以直接合并。
- 采集时间重叠，不代表观测对象具有因果关系。

### 12.5 Collection Coordination Result

组合采集必须输出：

- 任务执行情况。
- 实际采集时间范围。
- 各数据源时间质量。
- 数据源身份映射。
- 采集器资源开销。
- 跨源关联限制。

---

## 13. 安全与授权模型

### 13.1 Security by Default

默认只读、最小权限、最小干预。

### 13.2 Permission Category

包括：

- PROCESS_DISCOVERY。
- JMX_READ。
- ATTACH_ACCESS。
- JFR_CONTROL。
- JVMTI_LOAD。
- PROFILER_ACCESS。
- HEAP_DUMP。
- FILE_READ。
- NETWORK_ACCESS。
- RUNTIME_MODIFICATION。

### 13.3 Risk Level

- LOW。
- MEDIUM。
- HIGH。
- CRITICAL。

### 13.4 Authorization

授权必须关联：

- User 或 Agent。
- Target JVM。
- Collection Task。
- Operation Type。
- Permission Scope。
- Time Limit。
- Resource Budget。
- Approval Record。

### 13.5 High-risk Operation

以下操作必须具有显式授权：

- Heap Dump。
- 高频方法追踪。
- 动态字节码插桩。
- JVMTI Agent 动态加载。
- JVM 参数修改。
- 运行时行为变更。

### 13.6 Production Protection

生产环境必须支持：

- 只读策略。
- 高风险操作禁止策略。
- 采集开销限制。
- 最大并发任务数。
- 审批机制。
- 超时终止。
- 操作审计。
- 敏感数据保护。

### 13.7 Credential Protection

JMX 认证信息和远程采集凭据必须：

- 使用安全存储。
- 避免写入日志。
- 避免明文持久化。
- 支持凭据轮换。
- 限制使用范围。

---

## 14. 错误处理与恢复

### 14.1 Error Category

统一错误分类：

- TARGET_NOT_FOUND。
- TARGET_NOT_ACCESSIBLE。
- UNSUPPORTED_JVM。
- UNSUPPORTED_CAPABILITY。
- PERMISSION_DENIED。
- CONFIGURATION_INVALID。
- RESOURCE_LIMIT_EXCEEDED。
- COLLECTOR_INITIALIZATION_FAILED。
- COLLECTION_TIMEOUT。
- COLLECTION_INTERRUPTED。
- DATA_TRANSFER_FAILED。
- STORAGE_FAILED。
- PARSING_FAILED。
- NORMALIZATION_FAILED。
- UNKNOWN_ERROR。

### 14.2 Retry Policy

是否允许重试由错误类型决定。

适合重试：

- 暂时性连接失败。
- 临时文件系统错误。
- 短暂资源竞争。

不应自动重试：

- 权限拒绝。
- 不支持的 JVM。
- 明确违反安全策略。
- 不兼容配置。
- 高风险操作被拒绝。

### 14.3 Recovery

支持：

- 任务恢复。
- 部分数据保留。
- 文件校验。
- 失败任务重试。
- 采集状态重建。
- 孤立数据清理。

对于无法恢复的采集任务，必须保留最终状态和失败原因。

---

## 15. 在线采集与离线导入统一机制

### 15.1 Online Collector

在线采集器直接与目标运行环境交互。

### 15.2 Offline Importer

离线导入器读取已有数据资产。

二者都必须产生统一的 Collection Result 和 Data Asset。

### 15.3 执行差异

| 维度 | Online Collector | Offline Importer |
|---|---|---|
| 目标 | 运行中 JVM | 已存在数据 |
| 访问权限 | 进程/JVM 权限 | 文件读取权限 |
| 资源影响 | 可能影响目标 JVM | 主要影响分析主机 |
| 采集时间 | 实时或持续 | 原始数据历史时间 |
| 停止操作 | 需要终止采集 | 停止解析 |
| 失败处理 | 连接和采集恢复 | 文件读取和解析恢复 |
| 主要输出 | 运行时观测 | 原始数据资产 |

### 15.4 统一后处理

在线和离线数据应尽可能进入相同的解析和标准化流水线。

如果数据格式或采集能力不同，必须保留差异。

---

## 16. Collector Plugin 与扩展机制

### 16.1 Extension Model

平台支持内置 Collector 和扩展 Collector。

### 16.2 Built-in Collector

由产品自身维护、测试和发布。

### 16.3 External Collector

通过稳定接口接入外部采集器。

### 16.4 Plugin Contract

扩展采集器必须实现：

- Metadata。
- Capability Declaration。
- Configuration Schema。
- Initialization。
- Validation。
- Execution。
- Cancellation。
- Status Reporting。
- Result Reporting。
- Error Reporting。
- Cleanup。

### 16.5 Plugin Isolation

外部采集器不得直接获得不必要的系统权限。

建议采用：

- 独立进程。
- IPC。
- 权限白名单。
- 资源限制。
- 输出校验。
- 版本兼容性检查。

### 16.6 Plugin Version

采集器版本、协议版本和数据 Schema 版本必须分开管理。

---

## 17. 平台形态下的采集职责

### 17.1 Desktop

Desktop 负责：

- JVM 发现。
- 采集配置。
- 任务启动和停止。
- 采集状态展示。
- 授权确认。
- 资源开销提示。
- 采集结果管理。

### 17.2 CLI

CLI 负责：

- 自动化采集。
- 参数化采集。
- 任务状态查询。
- 采集取消。
- 离线导入。
- 结果导出。
- 脚本集成。

### 17.3 Agent Skill

Agent Skill 负责通过受控能力接口调用采集任务。

Agent 不应直接执行无限制系统命令或任意采集脚本。

### 17.4 统一执行核心

三种产品形态共享：

- Collector Registry。
- Collection Orchestrator。
- Resource Budget Manager。
- Data Ingestion Pipeline。
- Storage Integration。

交互方式可以不同，但采集语义必须一致。

---

## 18. 采集审计

### 18.1 Audit Record

每个采集任务必须产生审计记录。

### 18.2 Audit Fields

- audit_id
- task_id
- actor
- target
- collector
- operation
- authorization
- requested_at
- started_at
- finished_at
- status
- resource_usage
- output_references
- error_summary

### 18.3 Audit Integrity

审计记录不得随普通采集数据清理操作一起静默删除。

### 18.4 Audit Scope

必须覆盖：

- 任务创建。
- 配置修改。
- 权限审批。
- 任务启动。
- 任务取消。
- 运行时高风险操作。
- 采集失败。
- 数据导出。

---

## 19. Rust 技术映射建议

### 19.1 核心 Trait

```rust
#[async_trait::async_trait]
pub trait Collector: Send + Sync {
    fn metadata(&self) -> CollectorMetadata;

    fn capabilities(&self) -> Vec<CollectorCapability>;

    async fn validate(
        &self,
        context: &CollectionContext,
        config: &CollectorConfig,
    ) -> Result<ValidationResult, CollectorError>;

    async fn collect(
        &self,
        context: CollectionContext,
        config: CollectorConfig,
        sink: Box<dyn CollectionSink>,
    ) -> Result<CollectionResult, CollectorError>;

    async fn cancel(
        &self,
        task_id: &str,
    ) -> Result<(), CollectorError>;
}
```

### 19.2 Collector Metadata

```rust
pub struct CollectorMetadata {
    pub id: String,
    pub name: String,
    pub version: String,
    pub protocol_version: String,
    pub description: Option<String>,
}
```

### 19.3 Collector Capability

```rust
pub struct CollectorCapability {
    pub id: String,
    pub version: String,
    pub supported_jvm_versions: Vec<String>,
    pub supported_os: Vec<String>,
    pub resource_level: ResourceLevel,
    pub required_permissions: Vec<Permission>,
}
```

### 19.4 Collection Context

```rust
pub struct CollectionContext {
    pub task_id: String,
    pub target: RuntimeTarget,
    pub runtime_context: RuntimeContextRef,
    pub cancellation: CancellationToken,
    pub budget: ResourceBudget,
    pub authorization: AuthorizationContext,
}
```

### 19.5 Collection Sink

```rust
#[async_trait::async_trait]
pub trait CollectionSink: Send + Sync {
    async fn emit_raw(
        &self,
        data: RawDataEnvelope,
    ) -> Result<(), IngestionError>;

    async fn emit_artifact(
        &self,
        artifact: CollectionArtifact,
    ) -> Result<(), IngestionError>;

    async fn emit_status(
        &self,
        status: CollectionProgress,
    ) -> Result<(), IngestionError>;
}
```

### 19.6 Collection Result

```rust
pub struct CollectionResult {
    pub task_id: String,
    pub status: CollectionStatus,
    pub artifacts: Vec<ArtifactReference>,
    pub data_range: Option<TimeRange>,
    pub quality: DataQuality,
    pub warnings: Vec<CollectionWarning>,
    pub resource_usage: ResourceUsage,
}
```

### 19.7 技术实现约束

1. Collector 不应直接依赖 egui。
2. Collector 不应直接依赖 CLI 参数解析。
3. Collector 不应直接依赖 Agent 框架。
4. 所有采集任务必须支持取消。
5. 所有长时间任务必须支持进度报告。
6. 所有数据输出必须经过 CollectionSink。
7. 高风险 Collector 应支持进程隔离。
8. Collector Trait 不应承担所有通用调度和存储职责。
9. 异步执行不得阻塞 Tokio 核心工作线程。
10. 原生采集库调用应根据其线程安全和阻塞特性设计专用执行边界。

---

## 20. 测试与验证要求

### 20.1 Collector Contract Test

所有 Collector 必须通过统一契约测试：

- 元数据完整性。
- 能力声明正确性。
- 配置校验。
- 初始化。
- 执行。
- 取消。
- 错误处理。
- 部分结果。
- 资源报告。
- 数据溯源。

### 20.2 JVM Compatibility Test

覆盖：

- Java 8。
- Java 11。
- Java 17。
- Java 21。
- Java 25。

并覆盖不同 JDK 发行版和 HotSpot 版本。

具体支持范围以各采集器能力声明为准。

### 20.3 OS Compatibility Test

重点覆盖：

- Linux。
- Windows。
- macOS。

同时考虑容器环境、权限差异和不同 CPU 架构。

### 20.4 Performance Test

测试：

- 采集器 CPU 开销。
- 采集器内存开销。
- 目标 JVM 性能影响。
- 数据吞吐量。
- 丢失数据量。
- 文件输出速率。
- 长时间稳定性。

### 20.5 Security Test

测试：

- 权限拒绝。
- 未授权操作拦截。
- 高风险操作审批。
- 凭据保护。
- 资源预算限制。
- 任务取消。
- 采集器崩溃隔离。
- 插件权限边界。

---

## 21. 验收标准

### 21.1 架构

- [ ] 建立统一 Collection API。
- [ ] 建立 Collection Orchestrator。
- [ ] 建立 Collector Registry。
- [ ] 建立 Collector Capability。
- [ ] 建立统一数据接入管道。
- [ ] 建立在线与离线统一模型。

### 21.2 任务管理

- [ ] 统一任务生命周期。
- [ ] 统一任务状态。
- [ ] 支持任务取消。
- [ ] 支持超时。
- [ ] 支持部分结果。
- [ ] 支持任务恢复。
- [ ] 支持任务审计。

### 21.3 采集治理

- [ ] 资源预算。
- [ ] 采集开销分级。
- [ ] 目标 JVM 身份绑定。
- [ ] 权限管理。
- [ ] 高风险操作授权。
- [ ] 生产环境保护。

### 21.4 数据契约

- [ ] 统一 Raw Data Envelope。
- [ ] 统一 Artifact Reference。
- [ ] 统一 Collection Result。
- [ ] 统一 Data Quality。
- [ ] 统一 Provenance。
- [ ] 统一时间语义。
- [ ] 对接 JPA-02-012。

### 21.5 工程质量

- [ ] Rust Collector Trait。
- [ ] Collector Contract Test。
- [ ] 跨平台能力声明。
- [ ] JVM 版本兼容性声明。
- [ ] 采集器资源开销测试。
- [ ] 采集失败恢复测试。

---

## 22. 与其他规范的关系

| 规范 | 职责 |
|---|---|
| JPA-02-001 | 顶层领域本体 |
| JPA-02-002 | JVM 实例与运行环境身份 |
| JPA-02-003 | CPU 与 Profile 本体 |
| JPA-02-011 | 时间与关联语义 |
| JPA-02-012 | 统一性能数据模型 |
| JPA-03-001 | JVM 数据采集总体架构 |
| JPA-03-002 | JMX 采集实现 |
| JPA-03-003 | JFR 采集实现 |
| JPA-03-004 | Attach 与动态诊断 |
| JPA-03-005 | JVMTI Agent |
| JPA-03-006 | CPU Profiler 集成 |
| JPA-03-007 | HPROF 采集 |
| JPA-03-008 | GC Log 采集 |
| JPA-03-009 | OpenTelemetry 集成 |
| JPA-03-010 | 运行时探针与字节码增强 |

---

## 23. 规范结论

JPA-03-001 建立统一 JVM 数据采集总体架构。

本规范确立：

1. 八层采集架构。
2. 统一 Collector 抽象。
3. 统一 Collector Capability。
4. 统一 Collection Task 生命周期。
5. 统一 JVM 目标发现与身份绑定。
6. 统一在线、离线、持续、定时、按需和事件触发采集模式。
7. 统一资源预算和采集开销治理。
8. 统一数据接入契约。
9. 统一多采集器组合与协同。
10. 统一安全授权与操作审计。
11. Rust Collector Trait 和数据接入接口。
12. 与 JPA-02 统一性能数据模型的衔接。

**后续所有具体采集器必须遵循本规范定义的统一采集契约，但可以保留各自的底层技术实现和数据语义。**

