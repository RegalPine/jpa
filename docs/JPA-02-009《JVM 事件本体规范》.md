# JPA-02-009《JVM 事件本体规范》

**文档编号**：JPA-02-009  
**文档名称**：JVM 事件本体规范  
**版本**：V1.0  
**状态**：初稿  
**所属系列**：JPA-02 领域本体与数据模型

---

## 1. 编写目的

本规范定义 Java 虚拟机运行期间产生的事件及其领域语义，建立统一的 JVM Event 本体。

JVM 事件是平台进行运行时分析、性能诊断和根因分析的重要数据基础。

主要目标：

1. 建立统一的 JVM Event 概念体系。
2. 规范 JVM 事件的身份、分类、属性和生命周期。
3. 统一 JFR、GC Log、JVMTI、JMX 及其他采集来源的事件表达。
4. 区分原始事件、标准化事件、派生事件和推断事件。
5. 建立事件与 JVM Instance、Thread、Class、Method、Trace、Profile 等领域对象的关联关系。
6. 支持事件时间线、事件序列和跨域关联分析。
7. 支持事件数据质量评估、来源追溯和不确定性表达。
8. 为后续 JVM 内部机制分析和性能根因诊断提供统一语义基础。

## 2. 规范范围

### 2.1 包含范围

| 领域 | 事件类别 |
|---|---|
| JVM 生命周期 | JVM Start、JVM Shutdown |
| GC | GC Start、GC Phase、GC Finish |
| 内存 | Allocation、Heap Usage、Metaspace |
| 线程 | Thread Start、Thread End、Thread Park |
| 锁 | Monitor Enter、Monitor Wait、Lock Contention |
| Safepoint | Safepoint Begin、Safepoint End |
| VM Operation | VM Operation Start、VM Operation End |
| JIT | Compilation、Inlining、Deoptimization |
| 类加载 | Class Load、Class Unload |
| 类初始化 | Class Initialization |
| 代码缓存 | Code Cache、Compiled Code |
| 异常 | Exception、Error |
| 文件与 I/O | File Read、File Write、Socket I/O |
| 运行时诊断 | Diagnostic Event |
| 事件关联 | Event Correlation、Event Sequence |

### 2.2 不包含范围

- GC 分析业务语义：JPA-01-005。
- JVM 内部运行分析业务语义：JPA-01-009。
- 线程与锁本体：JPA-02-006。
- 类与方法本体：JPA-02-007。
- Trace 与 Span 本体：JPA-02-008。
- 性能诊断与证据本体：JPA-02-010。
- 时间与关联语义：JPA-02-011。
- JFR 具体采集实现：JPA-03-003。
- GC Log 具体解析实现：JPA-03-008。
- 事件处理引擎实现：JPA-04-001。

本规范定义事件的领域本体，不规定具体采集器、文件格式解析算法或事件处理引擎内部实现。

## 3. 核心设计原则

### 3.1 Event 是观测事实的载体

Event 表示某个运行时事实、状态变化或观测结果。

Event 不必然表示异常。

例如：

- GC 完成是正常运行事件。
- 类加载是正常运行事件。
- JIT 编译是正常运行事件。
- 线程等待可能是正常调度行为。

事件是否异常，应由后续分析结合上下文判断。

### 3.2 原始事件与标准化事件分离

原始事件必须保留其原始语义。

标准化事件用于跨数据源统一分析。

标准化不得破坏原始字段、单位、时间精度和来源信息。

### 3.3 事件与指标分离

Event 表示离散事实或状态变化。

Metric 表示在某个时间点或时间区间测量得到的数值。

例如：

- GC Start 是 Event。
- GC Duration 是事件派生指标。
- Heap Used 是 Metric。
- Class Load 是 Event。
- Loaded Class Count 是 Metric。

不能将所有运行时观测数据统一视为 Event。

### 3.4 事件与状态快照分离

Event 表示某一时刻或时间区间发生的事实。

Snapshot 表示某个时刻的状态集合。

例如：

- Thread Start 是 Event。
- Thread Dump 是 Snapshot。
- Heap Dump 是 Snapshot。
- JVM Shutdown 是 Event。

### 3.5 事件与推断结果分离

推断事件不能冒充原始事件。

例如：

- 原始 GC 事件：实际观测到 GC 执行。
- 派生事件：根据多个 GC 阶段构建的完整 GC Cycle。
- 推断事件：根据多次 GC 和内存变化识别出的潜在内存压力。

必须记录事件类型和生成方式。

---

## 4. JVM Event 顶层本体

### 4.1 Event

Event 是运行环境中某个可识别事实或状态变化的统一抽象。

建议属性：

| 属性 | 说明 |
|---|---|
| event_id | 事件唯一标识 |
| event_type | 事件类型 |
| event_category | 事件分类 |
| event_name | 事件名称 |
| event_source | 事件来源 |
| event_timestamp | 事件时间 |
| event_end_timestamp | 事件结束时间 |
| duration | 事件持续时间 |
| subject_id | 事件主体 |
| attributes | 事件属性 |
| event_origin | 原始或派生类型 |
| quality | 数据质量 |
| provenance | 来源溯源 |

### 4.2 Event Identity

Event Identity 表示事件在其来源及标准化体系中的唯一身份。

不能假定不同采集器生成的事件 ID 天然相同。

建议采用：

`Event Identity = Source Identity + Source Event Identity`

当来源没有提供事件 ID 时，可生成平台内部标识。

生成内部标识不能被解释为原始事件本身具有全局唯一 ID。

### 4.3 Event Category

建议一级分类：

| 分类编号 | 分类 |
|---|---|
| JVM-EC-01 | JVM Lifecycle |
| JVM-EC-02 | Garbage Collection |
| JVM-EC-03 | Memory |
| JVM-EC-04 | Thread |
| JVM-EC-05 | Lock |
| JVM-EC-06 | Safepoint |
| JVM-EC-07 | VM Operation |
| JVM-EC-08 | JIT Compilation |
| JVM-EC-09 | Class Loading |
| JVM-EC-10 | Code Cache |
| JVM-EC-11 | Exception |
| JVM-EC-12 | I/O |
| JVM-EC-13 | Runtime Diagnostic |
| JVM-EC-14 | Other Runtime Event |

上述分类是平台规范分类，不代表 JVM 厂商必须提供所有事件。

### 4.4 Event Origin

事件来源类型：

- RAW：原始采集事件。
- NORMALIZED：标准化事件。
- DERIVED：根据原始事件计算得到的派生事件。
- INFERRED：根据多个观测事实推断得到的事件。
- SYNTHETIC：由测试或模拟环境生成的事件。

### 4.5 Event Lifecycle

建议生命周期：

- OBSERVED。
- INGESTED。
- NORMALIZED。
- PROCESSED。
- ARCHIVED。
- REJECTED。

事件生命周期表示数据处理状态，不是 JVM 运行时事件自身的执行状态。

---

## 5. Event Temporal Model

### 5.1 Instant Event

Instant Event 表示发生于某个时间点的事件。

例如：

- Thread Start。
- Class Load。
- Exception Throw。
- Deoptimization。

### 5.2 Duration Event

Duration Event 表示具有开始和结束边界的事件。

例如：

- GC Cycle。
- Safepoint。
- JIT Compilation。
- Monitor Wait。
- VM Operation。

### 5.3 Interval Event

Interval Event 表示在指定时间区间内持续有效的运行时活动。

例如：

- 某段时间内的线程运行状态。
- 某段时间内的锁持有状态。
- 某段时间内的诊断任务执行。

### 5.4 Event Timestamp

Event Timestamp 至少应保留：

- 原始时间值。
- 原始时间单位。
- 时钟来源。
- 时间精度。
- 时间转换结果。
- 转换方式。

### 5.5 Event Duration

Duration 应区分：

- 原始来源提供的持续时间。
- 根据开始和结束时间计算的持续时间。
- 由其他指标估算的持续时间。

不得将估算持续时间标记为精确测量值。

### 5.6 Event Ordering

事件排序应优先依据可比较的时间信息。

当不同来源使用不同时间基准时，应记录时钟转换和误差。

不能仅根据数据库写入顺序判断 JVM 内部事件的发生顺序。

---

## 6. JVM 生命周期事件本体

### 6.1 JVM Start Event

表示 JVM 实例开始运行。

建议属性：

- jvm_instance_id
- process_id
- java_version
- jvm_version
- vm_vendor
- startup_arguments
- startup_time

### 6.2 JVM Shutdown Event

表示 JVM 实例结束运行。

建议属性：

- jvm_instance_id
- shutdown_time
- shutdown_type
- exit_code
- shutdown_reason

Shutdown Reason 可能未知。

### 6.3 JVM Lifecycle Relationship

JVM Start 和 JVM Shutdown 共同描述一次 JVMInstance 生命周期。

一次 JVM 重启必须创建新的 JVMInstance Identity。

PID 不得作为 JVM 生命周期的唯一标识。

### 6.4 JVM Crash Event

表示 JVM 发生异常终止。

需要区分：

- 正常退出。
- 非零退出码。
- JVM Crash。
- 操作系统终止。
- 容器或主机终止。
- 无法确认的失联。

不能仅凭连接断开认定 JVM Crash。

---

## 7. GC Event 本体

### 7.1 GC Event

GC Event 表示垃圾收集器执行过程中产生的事件。

建议属性：

- gc_event_id
- gc_id
- collector_name
- gc_cause
- gc_action
- gc_phase
- start_time
- end_time
- duration
- heap_before
- heap_after
- reclaimed_bytes
- source

### 7.2 GC Cycle

GC Cycle 表示一次完整的垃圾收集周期。

一个 GC Cycle 可以包含多个 GC Event 和多个 GC Phase。

### 7.3 GC Phase

GC Phase 表示 GC Cycle 内部的执行阶段。

例如：

- Mark。
- Prepare。
- Evacuate。
- Update References。
- Cleanup。
- Compact。

不同收集器的阶段划分不同。

不能将不同 GC 收集器的同名阶段直接认定为完全相同的实现行为。

### 7.4 GC Cause

GC Cause 表示触发 GC 的原因。

例如：

- Allocation Failure。
- System GC。
- Metadata GC Threshold。
- Explicit GC。
- Concurrent Cycle Trigger。

必须保留原始 Cause 字符串。

### 7.5 GC Pause Event

GC Pause Event 表示 GC 执行过程中造成应用线程暂停的事件。

需要区分：

- STW Pause。
- Concurrent Phase。
- Mixed Phase。
- Background Phase。

不能将整个 GC Cycle Duration 直接作为 STW Pause Duration。

### 7.6 GC 事件关系

```mermaid
graph TD
    A[GC Cycle] --> B[GC Phase]
    A --> C[GC Event]
    B --> D[GC Pause]
    B --> E[Concurrent Phase]
    C --> F[GC Cause]
    C --> G[Heap Before/After]
```

### 7.7 GC 数据约束

1. GC Cycle 不一定完全停顿应用线程。
2. Concurrent GC Duration 不等于 Application Pause Duration。
3. GC Cause 不一定能直接解释业务请求变慢。
4. Heap Before 和 Heap After 必须注明测量时点。
5. GC Phase 不能脱离具体收集器解释。
6. GC Event 的原始数据必须可追溯。

---

## 8. 内存事件本体

### 8.1 Memory Event

Memory Event 表示 JVM 内存管理过程中发生的离散事件。

例如：

- Object Allocation。
- Large Object Allocation。
- Metaspace Expansion。
- Metaspace Reclamation。
- Direct Buffer Allocation。
- Native Memory Allocation。

### 8.2 Allocation Event

Allocation Event 表示对象或内存区域的分配行为。

建议属性：

- allocation_id
- allocation_size
- allocation_type
- allocated_class
- thread_id
- allocation_stack
- allocation_source

### 8.3 Allocation Sampling

Allocation Sampling 表示通过采样方式观测内存分配活动。

采样结果不能直接解释为完整分配记录。

必须保留：

- sampling_strategy
- sample_weight
- sampling_interval
- estimated_allocation
- uncertainty

### 8.4 Memory Reclamation Event

表示某部分内存被回收或释放。

必须区分：

- Heap Object Reclamation。
- Native Memory Release。
- Direct Buffer Release。
- Metaspace Reclamation。

对象回收事件与实际操作系统物理内存归还不是同一概念。

### 8.5 Memory Event 与 Metric

Memory Event 记录离散变化。

Memory Metric 记录内存使用量、容量或占用比例。

不能由单个 Allocation Event 直接推导整个 JVM 的内存占用变化。

---

## 9. Thread Event 本体

### 9.1 Thread Event

Thread Event 表示线程生命周期或执行行为变化。

典型事件：

- Thread Start。
- Thread End。
- Thread Park。
- Thread Unpark。
- Thread Sleep。
- Thread Interrupt。
- Thread State Transition。

### 9.2 Thread Start Event

表示线程开始执行。

应关联：

- Thread Identity。
- Thread Type。
- Thread Name。
- JVM Instance。
- Start Timestamp。

### 9.3 Thread End Event

表示线程执行结束。

必须区分线程正常结束和进程异常终止造成的观测缺失。

### 9.4 Thread State Event

表示线程状态变化。

状态可以包括：

- RUNNABLE。
- BLOCKED。
- WAITING。
- TIMED_WAITING。
- TERMINATED。
- UNKNOWN。

具体状态应保留来源定义。

### 9.5 Virtual Thread Event

支持：

- Virtual Thread Start。
- Virtual Thread End。
- Virtual Thread Mount。
- Virtual Thread Unmount。
- Virtual Thread Pinning（仅在来源可观测时）。

Mount 和 Unmount 必须保留时间语义及 Carrier Thread Identity。

### 9.6 Thread Event 约束

1. RUNNABLE 不代表线程持续消耗 CPU。
2. Thread State 不等于操作系统线程调度状态。
3. Thread Park 不必然意味着锁竞争。
4. Virtual Thread 与 Carrier Thread 必须分离。
5. 单次 Thread Dump 不能替代线程生命周期事件。

---

## 10. Lock Event 本体

### 10.1 Lock Event

Lock Event 表示锁相关运行时行为。

包括：

- Monitor Enter。
- Monitor Enter Blocked。
- Monitor Wait。
- Monitor Notify。
- Monitor Exit。
- Explicit Lock Attempt。
- Explicit Lock Acquired。
- Explicit Lock Released。
- Lock Contention。

### 10.2 Monitor Event

Monitor Event 表示 Java 内置 Monitor 的相关行为。

应尽可能关联：

- Monitor Identity。
- Owner Thread。
- Contending Thread。
- Class Identity。
- Event Timestamp。

### 10.3 Explicit Lock Event

Explicit Lock Event 表示显式锁实现中的运行时事件。

例如：

- ReentrantLock。
- ReadWriteLock。
- AQS-based Lock。

只有采集器能够可靠识别时才建立具体锁类型。

### 10.4 Lock Contention Event

表示线程因竞争锁资源而发生等待。

必须区分：

- 已确认锁竞争。
- 观测到锁等待。
- 推断的潜在锁竞争。

不能将所有 WAITING 线程都归类为锁竞争。

### 10.5 Deadlock Event

Deadlock Event 表示存在可证明的循环等待关系。

应关联：

- 线程集合。
- 锁集合。
- 等待关系。
- 证据来源。

缺乏完整等待环证据时只能记录 Deadlock Candidate。

---

## 11. Safepoint Event 本体

### 11.1 Safepoint Event

Safepoint Event 表示 JVM 进入或离开 Safepoint 的相关事件。

建议属性：

- safepoint_id
- begin_time
- end_time
- time_to_safepoint
- safepoint_duration
- operation_name
- affected_threads
- source

### 11.2 Safepoint Begin

表示 JVM 开始请求或进入 Safepoint 过程。

应区分请求开始和所有必要线程到达 Safepoint 的时刻。

### 11.3 Safepoint End

表示 Safepoint 结束。

### 11.4 Time To Safepoint

Time To Safepoint 表示 JVM 从发起 Safepoint 请求到满足 Safepoint 条件所经历的时间。

该指标与 Safepoint 停顿时间不是同一概念。

### 11.5 Safepoint Duration

表示处于 Safepoint 状态的持续时间。

必须说明来源对起止时间的定义。

### 11.6 Safepoint 约束

1. Safepoint 不等于 GC。
2. Safepoint 不必然由 GC 引起。
3. Time To Safepoint 不等于 Safepoint Duration。
4. Safepoint 时间与业务延迟重叠不必然证明因果关系。
5. 必须保留 Safepoint 原始事件类型和来源。

---

## 12. VM Operation Event 本体

### 12.1 VM Operation

VM Operation 表示 JVM 执行的内部虚拟机操作。

可能包括：

- GC 相关操作。
- Deoptimization。
- 类重定义。
- Code Cache 清理。
- 运行时管理操作。

### 12.2 VM Operation Event

建议属性：

- vm_operation_id
- operation_name
- operation_mode
- start_time
- end_time
- duration
- safepoint_required
- source

### 12.3 VM Operation Mode

可根据来源记录：

- SAFEPOINT。
- CONCURRENT。
- SYNCHRONOUS。
- ASYNCHRONOUS。
- UNKNOWN。

具体模式必须遵循采集器语义。

### 12.4 VM Operation 与 Safepoint

VM Operation 可能需要 Safepoint，也可能不需要。

不能建立 VM Operation 与 Safepoint 的一对一强制关系。

### 12.5 事件约束

VM Operation Duration 不能直接等同于应用停顿时间。

需要结合 Safepoint、线程状态和应用请求数据分析。

---

## 13. JIT Compilation Event 本体

### 13.1 Compilation Event

Compilation Event 表示 JVM JIT 编译器执行编译活动。

建议属性：

- compilation_id
- method_identity
- compilation_level
- compiler
- compile_start_time
- compile_end_time
- compile_duration
- code_size
- compilation_result

### 13.2 Compilation Level

应支持来源定义的编译层级。

例如 HotSpot C1/C2 和 Tiered Compilation。

不同 JVM 实现可能具有不同层级定义。

### 13.3 Inlining Event

Inlining Event 表示编译过程中发生的方法内联行为。

建议属性：

- caller_method
- callee_method
- bytecode_position
- compilation_id
- inline_result

### 13.4 Deoptimization Event

Deoptimization Event 表示编译代码退出或回退到解释执行等运行状态的相关事件。

建议属性：

- method_identity
- deoptimization_reason
- compilation_level
- timestamp
- source

### 13.5 On-Stack Replacement Event

OSR Event 表示运行中方法的执行状态转换到编译代码的相关事件。

应保留：

- method_identity。
- bytecode_position。
- compilation_level。
- transition_time。

### 13.6 JIT Event 约束

1. 编译事件不等于方法执行事件。
2. 方法被编译不代表一定存在性能改善。
3. Deoptimization 不必然导致严重性能问题。
4. 内联关系不能仅根据方法调用关系推断。
5. 编译层级应保留原始来源语义。

---

## 14. Class Loading Event 本体

### 14.1 Class Load Event

表示 JVM 加载类定义。

建议属性：

- class_identity
- class_name
- class_loader_identity
- load_time
- source
- class_origin

### 14.2 Class Unload Event

表示 JVM 卸载类定义。

应关联原始 Class Identity。

不能仅根据类名判断卸载对象。

### 14.3 Class Initialization Event

表示类初始化过程。

必须与 Class Loading 分离。

类加载成功不代表类初始化一定已经完成。

### 14.4 Class Redefinition Event

表示类定义发生重新定义或增强。

应保留：

- 原始类定义版本。
- 新类定义版本。
- 重定义来源。
- 时间。
- 相关工具。

### 14.5 Class Event 约束

1. 类名不等于 Class Identity。
2. ClassLoader 必须参与类身份区分。
3. Class Load 和 Class Initialization 不可合并。
4. Class Unload 需要有可靠事件证据。
5. 类数量增长不能直接证明 ClassLoader 泄漏。

---

## 15. Code Cache Event 本体

### 15.1 Code Cache Event

表示 JVM 代码缓存区域发生的相关事件。

包括：

- Code Cache Allocation。
- Code Cache Full。
- Code Cache Flush。
- Compiled Code Installation。
- Compiled Code Removal。

### 15.2 Code Cache Snapshot

Code Cache Snapshot 表示某个时间点代码缓存使用状态。

应与离散 Code Cache Event 分离。

### 15.3 Code Cache 属性

建议记录：

- code_cache_region
- capacity
- used
- free
- reserved
- timestamp
- source

### 15.4 约束

Code Cache 使用率高不必然表示异常。

必须结合容量变化、编译行为、编译失败和 JVM 配置进行分析。

---

## 16. Exception Event 本体

### 16.1 Exception Event

表示 JVM 运行过程中发生的异常事件。

建议属性：

- exception_id
- exception_type
- exception_message
- throwing_method
- thread_identity
- stack_trace
- timestamp
- source

### 16.2 Exception Throw

表示异常被抛出。

### 16.3 Exception Catch

表示异常被捕获。

只有采集器能够可靠观测时才记录 Catch Event。

### 16.4 Exception Propagation

表示异常沿调用栈传播的行为。

不能将一次异常传播过程中的多条记录直接视为多个独立业务错误。

### 16.5 Exception 与 Error

需要区分 Java Exception、Java Error 及其他运行时异常分类。

具体类型应保留 JVM 原始语义。

---

## 17. I/O Event 本体

### 17.1 I/O Event

表示 JVM 进程执行 I/O 操作的相关事件。

包括：

- File Read。
- File Write。
- Socket Read。
- Socket Write。
- Network Connect。
- Network Accept。
- Socket Close。

### 17.2 I/O Event 属性

建议记录：

- operation_type
- resource_identity
- bytes
- duration
- thread_identity
- endpoint
- timestamp
- source

### 17.3 I/O Duration

I/O Duration 表示可观测操作的持续时间。

不能将操作持续时间直接认定为设备服务时间。

该时间可能包含调度、排队、缓冲、网络等待和其他开销。

### 17.4 I/O 事件约束

采集器未能观测的 I/O 活动必须允许缺失。

不能根据缺少 I/O Event 推断 JVM 没有发生 I/O。

---

## 18. Diagnostic Event 本体

### 18.1 Diagnostic Event

Diagnostic Event 表示平台主动诊断操作产生的事件。

例如：

- Attach Start。
- Attach Success。
- Attach Failure。
- Thread Dump Generated。
- Heap Dump Generated。
- Profile Started。
- Profile Stopped。
- Agent Installed。
- Agent Removed。

### 18.2 Diagnostic Event 属性

建议记录：

- diagnostic_session_id
- diagnostic_task_id
- action_type
- target_jvm_instance_id
- operator
- authorization
- start_time
- end_time
- result
- resource_cost
- source

### 18.3 主动诊断与被动观测

必须区分：

- Passive Observation。
- Active Diagnostic Action。

主动诊断可能改变目标 JVM 的资源使用和运行行为。

### 18.4 诊断事件约束

1. 主动诊断操作必须记录授权信息。
2. 诊断操作必须保留审计记录。
3. Heap Dump 和高开销 Profile 必须记录采集开销。
4. 诊断操作失败不得伪装为目标 JVM 故障。
5. 诊断结果必须与原始 JVM 事件分离。

---

## 19. Event Sequence 与 Event Correlation

### 19.1 Event Sequence

Event Sequence 表示按照时间和关联关系组织的事件序列。

典型序列：

- JVM Start → Class Load → JIT Compilation。
- GC Start → GC Phase → GC Finish。
- Safepoint Begin → VM Operation → Safepoint End。
- Thread Start → Thread State Change → Thread End。

事件序列可以包含缺失节点。

### 19.2 Event Correlation

Event Correlation 表示不同事件之间存在可验证的关联。

关联维度：

- JVM Instance。
- Process。
- Thread。
- Class。
- Method。
- Trace。
- Span。
- 时间窗口。
- 采集来源。

### 19.3 Correlation Type

建议类型：

- DIRECT_IDENTITY。
- SHARED_CONTEXT。
- THREAD_TIME。
- JVM_TIME.
- TEMPORAL_OVERLAP。
- SEQUENCE_BASED。
- INFERRED。
- UNKNOWN。

### 19.4 Correlation Confidence

关联置信度应考虑：

- 身份匹配可靠性。
- 时间精度。
- 数据完整性。
- 线程关联可靠性。
- 采集器覆盖能力。
- 上下文传播完整性。

置信度不是因果关系强度的替代品。

### 19.5 Causal Relationship

只有存在充分机制和证据时，才可以建立因果关系。

Event Correlation 不应自动升级为 Causal Relationship。

---

## 20. 领域关系定义

| 主体 | 关系 | 客体 | 基数 | 说明 |
|---|---|---|---|---|
| JVM Instance | PRODUCES | Event | 1:N | JVM 产生事件 |
| Event | HAS_SOURCE | Event Source | N:1 | 事件来源 |
| Event | HAS_TIMESTAMP | Event Timestamp | N:1 | 时间信息 |
| GC Cycle | CONTAINS | GC Phase | 1:N | GC 阶段 |
| GC Cycle | CONTAINS | GC Event | 1:N | GC 事件 |
| Thread | PRODUCES | Thread Event | 1:N | 线程事件 |
| Thread Event | REFERENCES | Thread | N:1 | 线程身份 |
| Lock Event | REFERENCES | Lock | N:0..1 | 锁对象 |
| Safepoint Event | ASSOCIATED_WITH | VM Operation | N:N | VM 操作关联 |
| Compilation Event | COMPILES | Method | N:1 | 编译方法 |
| Inlining Event | REFERENCES | Method | N:N | 内联方法 |
| Class Event | REFERENCES | Class | N:1 | 类定义 |
| Exception Event | REFERENCES | Method | N:0..1 | 抛出方法 |
| Event | CORRELATED_WITH | Span | N:N | 调用链关联 |
| Event | CORRELATED_WITH | Profile Sample | N:N | Profile 关联 |
| Event | DERIVED_FROM | Event | N:N | 派生来源 |
| Event | CORRELATED_WITH | Event | N:N | 事件关联 |

关系必须支持：

- relationship_id
- source_id
- target_id
- relationship_type
- valid_from
- valid_to
- evidence_source
- confidence
- provenance

---

## 21. 原始事件与标准化事件模型

### 21.1 Raw Event

Raw Event 保存采集器提供的原始事件内容。

建议字段：

- raw_event_id
- source_id
- source_event_type
- raw_timestamp
- raw_duration
- raw_payload
- raw_unit
- source_version
- ingestion_time

### 21.2 Normalized Event

Normalized Event 是按照统一领域模型转换后的事件。

建议字段：

- event_id
- event_type
- event_category
- subject_identity
- normalized_timestamp
- normalized_duration
- normalized_attributes
- normalization_version
- source_reference

### 21.3 Derived Event

Derived Event 是根据多个原始事件或标准化事件生成的事件。

例如：

- GC Cycle。
- Compilation Session。
- Safepoint Interval。
- Class Loading Burst。
- Thread State Interval。

### 21.4 Inferred Event

Inferred Event 是根据观测数据和分析规则推断的事件。

例如：

- Potential Lock Starvation。
- Potential GC Pressure。
- Potential ClassLoader Leak。
- Potential Thread Pool Exhaustion。

必须标记：

- inference_rule。
- inference_version。
- input_evidence。
- confidence。
- uncertainty。

### 21.5 转换关系

```mermaid
flowchart TD
    A[采集器原始数据] --> B[Raw Event]
    B --> C[Normalized Event]
    C --> D[Derived Event]
    C --> E[分析规则]
    D --> E
    E --> F[Inferred Event]
    F --> G[诊断与证据模型]
```

原始事件必须可追溯。

标准化和派生过程必须支持版本管理。

---

## 22. 事件来源本体

### 22.1 Event Source

Event Source 表示产生或提供事件数据的采集来源。

建议属性：

- source_id
- source_type
- source_name
- source_version
- source_configuration
- runtime_environment
- collection_mode

### 22.2 Source Type

建议支持：

- JFR。
- GC Log。
- JVMTI。
- Java Agent。
- JMX。
- Async Profiler。
- Linux perf。
- Operating System。
- OpenTelemetry。
- Diagnostic Tool。
- Custom Collector。

### 22.3 Source Metadata

必须尽可能保留：

- JDK Version。
- JVM Vendor。
- JVM Version。
- OS。
- CPU Architecture。
- Collector Version。
- Collector Configuration。
- Event Schema Version。
- Sampling Configuration。

### 22.4 Source Capability

不同来源支持的事件类型和事件精度不同。

应建立 Source Capability 描述。

例如：

- 是否支持 Thread CPU Time。
- 是否支持 Safepoint Event。
- 是否支持虚拟线程事件。
- 是否支持 Allocation Event。
- 是否支持 Native Stack。
- 是否支持完整 GC Phase。

不能假设所有来源提供相同的观测能力。

---

## 23. Rust 类型体系映射建议

### 23.1 Event Identity

```rust
struct EventId(String);
struct EventSourceId(String);
struct JvmInstanceId(String);
```

### 23.2 Event

```rust
struct JvmEvent {
    id: EventId,
    event_type: String,
    category: EventCategory,
    origin: EventOrigin,
    timestamp: EventTimestamp,
    duration: Option<EventDuration>,
    source_id: EventSourceId,
    subject: Option<EventSubject>,
    attributes: Vec<EventAttribute>,
    quality: EventQuality,
}

enum EventOrigin {
    Raw,
    Normalized,
    Derived,
    Inferred,
    Synthetic,
}

enum EventCategory {
    JvmLifecycle,
    GarbageCollection,
    Memory,
    Thread,
    Lock,
    Safepoint,
    VmOperation,
    JitCompilation,
    ClassLoading,
    CodeCache,
    Exception,
    Io,
    RuntimeDiagnostic,
    Other,
}
```

### 23.3 Event Timestamp

```rust
struct EventTimestamp {
    raw_value: i128,
    raw_unit: TimeUnit,
    normalized_unix_nanos: Option<i128>,
    clock_source: ClockSource,
    precision_nanos: Option<u64>,
}

enum TimeUnit {
    Nanoseconds,
    Microseconds,
    Milliseconds,
    Seconds,
    Unknown,
}

enum ClockSource {
    WallClock,
    Monotonic,
    JfrClock,
    CollectorClock,
    Unknown,
}
```

### 23.4 Event Duration

```rust
struct EventDuration {
    raw_value: Option<i128>,
    normalized_nanos: Option<i128>,
    derivation: DurationDerivation,
}

enum DurationDerivation {
    SourceProvided,
    CalculatedFromTimestamps,
    Estimated,
    Unknown,
}
```

### 23.5 Event Quality

```rust
struct EventQuality {
    complete: bool,
    truncated: bool,
    clock_uncertain: bool,
    symbol_resolved: bool,
    confidence: Option<f64>,
    warnings: Vec<String>,
}
```

### 23.6 类型设计约束

1. Event Type 应支持扩展，不应将厂商事件名称丢弃。
2. 原始事件属性必须允许动态字段。
3. 时间必须保留原始值和规范化值。
4. Duration 必须表达计算方式。
5. Raw、Normalized、Derived、Inferred 必须区分。
6. Event Source 必须可追溯。
7. Event Quality 必须允许未知状态。

---

## 24. SQLite 存储映射建议

建议建立以下数据表：

| 表 | 用途 |
|---|---|
| jvm_event | 标准化事件 |
| raw_event | 原始事件 |
| event_source | 事件来源 |
| event_type_definition | 事件类型定义 |
| event_attribute | 事件属性 |
| event_timestamp | 事件时间信息 |
| event_relationship | 事件关系 |
| event_derivation | 事件派生记录 |
| event_sequence | 事件序列 |
| event_correlation | 事件关联 |
| event_quality | 数据质量 |
| gc_cycle_event | GC Cycle |
| gc_phase_event | GC Phase |
| safepoint_event | Safepoint |
| vm_operation_event | VM Operation |
| compilation_event | JIT 编译 |
| class_lifecycle_event | 类生命周期 |
| thread_lifecycle_event | 线程生命周期 |
| diagnostic_event | 诊断事件 |

存储原则：

1. 原始数据和标准化数据分层保存。
2. 大型原始事件文件使用文件存储。
3. SQLite 保存索引、元数据和关联关系。
4. 高频事件支持批量写入。
5. 事件表按 JVM Instance 和时间建立索引。
6. 支持时间范围查询。
7. 支持事件类型查询。
8. 支持事件来源查询。
9. 支持原始数据重放。
10. 支持事件 Schema 版本迁移。

---

## 25. 数据质量与一致性约束

### 25.1 身份约束

- Event 必须具有内部身份。
- 原始来源身份必须尽可能保留。
- JVM Event 必须关联 JVM Instance，无法确定时允许缺失并标记原因。
- Thread Event 应尽可能关联 Thread Identity。
- Class Event 应尽可能关联 Class Identity。

### 25.2 时间约束

- Instant Event 应具有事件时间。
- Duration Event 应具有可验证的时间边界或来源持续时间。
- 结束时间不得早于开始时间。
- 时钟转换必须保留原始信息。
- 跨来源时间比较必须考虑精度和误差。

### 25.3 来源约束

- Raw Event 必须记录来源。
- Normalized Event 必须记录转换规则版本。
- Derived Event 必须记录输入事件。
- Inferred Event 必须记录推断规则和证据。
- 无法确定来源的数据不得伪装为原始 JVM Event。

### 25.4 语义约束

- Event 不等于 Metric。
- Event 不等于 Snapshot。
- GC Cycle 不等于 GC Pause。
- Safepoint 不等于 GC。
- VM Operation 不必然导致全局停顿。
- JIT Compilation 不等于方法执行。
- Thread State 不等于 CPU 使用状态。
- 事件相关性不等于因果关系。

### 25.5 数据质量约束

必须支持：

- 丢失事件。
- 重复事件。
- 乱序事件。
- 时间不确定。
- 字段缺失。
- 符号无法解析。
- 采集器能力不足。
- 事件截断。
- 格式版本不兼容。

不得将数据质量问题隐藏在标准化转换过程中。

---

## 26. 事件模型版本与扩展

### 26.1 Event Schema Version

每个标准化事件必须记录 Schema Version。

### 26.2 Event Type Registry

建立统一事件类型注册表。

注册信息至少包括：

- event_type_id
- canonical_name
- category
- description
- supported_sources
- required_attributes
- optional_attributes
- schema_version

### 26.3 Vendor Event Mapping

厂商或 JVM 实现特有事件可以映射到标准事件类型。

映射必须保留：

- 原始事件名。
- 原始来源。
- 标准事件类型。
- 映射规则。
- 语义差异说明。

### 26.4 未知事件

未知事件不得直接丢弃。

应支持以 Raw Event 形式保存，等待后续解析和类型注册。

---

## 27. 与其他 JPA 规范的边界

| 规范 | 职责 |
|---|---|
| JPA-02-001 | 顶层领域本体 |
| JPA-02-002 | JVM 实例与运行环境 |
| JPA-02-003 | CPU 与 Profile |
| JPA-02-004 | 内存与对象引用 |
| JPA-02-005 | GC 事件业务领域 |
| JPA-02-006 | 线程与锁 |
| JPA-02-007 | 类与方法 |
| JPA-02-008 | Trace 与 Span |
| JPA-02-010 | 性能诊断与证据 |
| JPA-02-011 | 时间与关联语义 |
| JPA-02-012 | 统一性能数据模型 |
| JPA-03-003 | JFR 采集 |
| JPA-03-008 | GC Log 采集 |
| JPA-04-001 | 统一事件处理引擎 |

---

## 28. 验收标准

### 28.1 事件基础模型

- [ ] 支持统一 Event Identity。
- [ ] 支持 Event Category。
- [ ] 支持 Event Origin。
- [ ] 支持 Instant Event。
- [ ] 支持 Duration Event。
- [ ] 支持 Interval Event。
- [ ] 支持 Event Lifecycle。

### 28.2 JVM 事件覆盖

- [ ] 支持 JVM Lifecycle Event。
- [ ] 支持 GC Event。
- [ ] 支持 Memory Event。
- [ ] 支持 Thread Event。
- [ ] 支持 Lock Event。
- [ ] 支持 Safepoint Event。
- [ ] 支持 VM Operation Event。
- [ ] 支持 JIT Compilation Event。
- [ ] 支持 Class Loading Event。
- [ ] 支持 Code Cache Event。
- [ ] 支持 Exception Event。
- [ ] 支持 I/O Event。
- [ ] 支持 Diagnostic Event。

### 28.3 数据治理

- [ ] 支持 Raw Event。
- [ ] 支持 Normalized Event。
- [ ] 支持 Derived Event。
- [ ] 支持 Inferred Event。
- [ ] 支持 Event Source。
- [ ] 支持 Event Schema Version。
- [ ] 支持事件溯源。
- [ ] 支持数据质量描述。

### 28.4 跨域关联

- [ ] 支持 JVM Instance 关联。
- [ ] 支持 Thread 关联。
- [ ] 支持 Class/Method 关联。
- [ ] 支持 Trace/Span 关联。
- [ ] 支持 Profile 关联。
- [ ] 支持 Event Sequence。
- [ ] 支持 Event Correlation。
- [ ] 支持关联置信度和证据来源。

---

## 29. 规范结论

JPA-02-009 建立 JVM 运行时事件的统一领域本体。

本规范确立以下核心约束：

1. JVM Event 是运行时事实的统一表达。
2. 原始事件、标准化事件、派生事件和推断事件必须分离。
3. Event、Metric 和 Snapshot 必须保持语义独立。
4. GC Cycle、GC Phase 和 GC Pause 必须分层表达。
5. Safepoint、VM Operation 和 GC 不能混为一谈。
6. Thread、Lock、JIT、Class Loading 等事件必须具有明确领域语义。
7. 所有事件必须保留来源、时间和数据质量信息。
8. 跨域事件关联必须记录证据和不确定性。
9. 时间相关性不能直接推导因果关系。
10. 未知事件应允许保留和扩展，不能在标准化过程中丢弃。

**本规范为 JVM 事件统一建模、运行时事件时间线、跨域性能关联和证据驱动诊断建立基础。**