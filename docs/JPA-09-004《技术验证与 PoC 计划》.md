# JPA-09-004《技术验证与 PoC 计划》

- **文档编号**：JPA-09-004
- **文档名称**：技术验证与 PoC 计划
- **版本**：V1.0
- **状态**：初稿
- **所属体系**：JPA — Java Performance Analysis
- **上位规范**：JPA-09-001《产品研发实施计划》
- **关联规范**：
  - JPA-09-002《研发任务分解与工作包规范》
  - JPA-09-003《工程仓库与模块实施规范》
  - JPA-07《技术架构规范》
  - JPA-08《测试与验证规范》

---

## 1. 制定目的

本规范规定 JPA 项目正式开发前及开发过程中的技术验证活动。

PoC（Proof of Concept）不是产品功能的简化实现，而是针对关键技术假设进行可重复、可测量、可评审的工程实验。

主要目标：

1. 验证 Rust 技术体系能否满足产品目标。
2. 验证 JVM 数据格式解析的可行性。
3. 验证大规模性能数据的存储和查询方案。
4. 验证关键分析算法的正确性与性能。
5. 验证在线 JVM 诊断的可行性和安全边界。
6. 验证 Desktop 对大规模分析结果的展示能力。
7. 识别技术方案的限制和替代路径。
8. 为正式架构决策提供客观实验依据。

本规范要求所有关键技术决策均有实验结果、数据证据和决策记录。

## 2. PoC 管理原则

### 2.1 假设驱动

每项 PoC 必须明确：

- 技术假设。
- 待验证问题。
- 实验输入。
- 实验方法。
- 预期结果。
- 测量指标。
- 通过条件。
- 失败条件。
- 备选方案。

不能仅以“能够运行”作为技术验证通过标准。

### 2.2 真实性

尽量使用真实 JVM 生成的数据。

Mock 数据可以用于早期接口验证，但不能代替真实格式、真实采集行为和真实数据规模验证。

### 2.3 可复现性

所有 PoC 必须记录：

- Git Commit。
- Rust Toolchain。
- 依赖版本。
- 操作系统。
- CPU 型号。
- 内存容量。
- JVM 版本。
- 数据集版本。
- 测试参数。
- 执行命令。
- 原始测量结果。

### 2.4 正确性优先

性能优化不得改变领域语义。

以下语义必须作为验证重点：

- CPU Time 不等于 Wall-clock Time。
- CPU Sample Count 不等于方法精确调用次数。
- Heap Dump 不等于对象分配历史。
- GC Pause 与请求延迟同时上升不直接证明因果。
- RUNNABLE 不等于线程正在消耗 CPU。
- Span 时间重叠不等于方法调用关系。
- Profile Weight 不等于无误差的精确 CPU 时间。

### 2.5 风险分级

| 等级 | 定义 | 处理要求 |
|---|---|---|
| T0 | 影响整体架构的关键风险 | 正式开发前必须验证 |
| T1 | 影响核心能力的风险 | 对应模块实施前验证 |
| T2 | 影响性能或体验的风险 | 迭代过程中验证 |
| T3 | 可替换的普通技术风险 | 按需验证 |

---

## 3. PoC 总体规划

### 3.1 验证领域

| 编号 | 验证领域 | 优先级 |
|---|---|---|
| POC-01 | Rust 工程与执行模型 | T0 |
| POC-02 | JVM 运行环境识别 | T0 |
| POC-03 | JFR 文件解析 | T0 |
| POC-04 | HPROF 文件解析 | T0 |
| POC-05 | CPU Profile 解析 | T0 |
| POC-06 | 统一事件数据模型 | T0 |
| POC-07 | SQLite 与列式数据存储 | T0 |
| POC-08 | 大规模数据处理 | T0 |
| POC-09 | 对象图与支配树 | T0 |
| POC-10 | Profile 聚合与火焰图 | T0 |
| POC-11 | GC 与线程分析 | T1 |
| POC-12 | Trace 关联分析 | T1 |
| POC-13 | JVM 在线采集 | T1 |
| POC-14 | 在线诊断安全与开销 | T0 |
| POC-15 | egui 大数据可视化 | T0 |
| POC-16 | CLI 与 Agent Skill 集成 | T1 |
| POC-17 | 综合诊断与证据分析 | T1 |
| POC-18 | 跨平台兼容 | T1 |

### 3.2 验证批次

```text
Batch A：基础工程
  POC-01
  POC-02
  POC-06

Batch B：数据格式
  POC-03
  POC-04
  POC-05

Batch C：存储和算法
  POC-07
  POC-08
  POC-09
  POC-10
  POC-11
  POC-12

Batch D：在线诊断
  POC-13
  POC-14

Batch E：产品交互
  POC-15
  POC-16

Batch F：综合验证
  POC-17
  POC-18
```

批次之间存在依赖，但同一批次中部分实验可以并行执行。

---

## 4. POC-01：Rust 工程与执行模型验证

### 4.1 验证目标

确认 Rust 能够承担：

- 多源数据解析。
- 高并发 I/O。
- CPU 密集型分析。
- 大规模数据处理。
- 任务取消与恢复。
- Desktop 与 CLI 共用业务能力。

### 4.2 技术假设

- Tokio 适合异步任务协调。
- CPU 密集型工作可以通过独立 Worker Pool 隔离。
- Rust 所有权模型有助于控制大型数据处理中的内存安全。
- Workspace 可以支持独立模块构建和测试。

### 4.3 实验内容

1. 创建最小 Cargo Workspace。
2. 实现 Tokio 异步任务。
3. 实现独立 CPU Worker Pool。
4. 实现 Blocking I/O 隔离。
5. 实现有界 Channel。
6. 实现任务取消。
7. 实现任务进度。
8. 实现内存预算。
9. 实现 Desktop 与 CLI 共用 Application Service。

### 4.4 实验负载

构造混合任务：

- 100 个异步 I/O 任务。
- 10 个 CPU 密集型任务。
- 5 个阻塞 I/O 任务。
- 大规模数据分批处理任务。
- 随机取消和超时任务。

以上数字是 PoC 的初始实验参数，不代表产品并发能力承诺。

### 4.5 测量指标

- Worker 饥饿。
- CPU 利用率。
- 内存峰值。
- 任务吞吐量。
- 任务调度延迟。
- 取消响应时间。
- 系统稳定性。

### 4.6 通过条件

- CPU 密集型任务不会持续阻塞 Tokio 核心 Worker。
- 有界 Channel 能够形成有效背压。
- 任务取消不会造成资源泄漏。
- 内存预算超限时能够安全停止或降级。
- Desktop 与 CLI 可以调用同一 Application Service。

### 4.7 失败处理

如果单一 Tokio Runtime 无法满足隔离要求，应采用：

- 多 Runtime。
- 专用线程池。
- 独立 Worker Process。

最终方案必须通过压力测试决定，不预先假设单一执行模型适用于所有任务。

---

## 5. POC-02：JVM 运行环境识别验证

### 5.1 验证目标

验证 JPA 能否准确识别本机 JVM 进程、运行环境和诊断能力。

### 5.2 实验范围

- JVM 进程发现。
- PID。
- 命令行。
- JVM 版本。
- JVM Vendor。
- Java Home。
- JVM 参数。
- 操作系统。
- CPU 架构。
- 容器环境。
- 进程权限。
- Attach 可用性。
- JMX 可用性。

### 5.3 环境矩阵

至少覆盖：

| 维度 | 测试环境 |
|---|---|
| Java | 8、11、17、21、25 |
| JVM | HotSpot 优先 |
| OS | Windows、macOS、Linux |
| 架构 | x86_64、ARM64 |
| 部署 | 本机、容器 |
| 权限 | 同用户、不同用户、受限权限 |

### 5.4 重点验证

1. 多个 JVM 同时运行。
2. JVM 进程启动和退出。
3. 进程 PID 复用。
4. 不同用户启动的 JVM。
5. 容器 PID Namespace。
6. 容器 CPU 和内存限制。
7. Attach 禁用或不可用。
8. JVM 版本无法可靠识别。

### 5.5 通过条件

- JVM 实例身份不只依赖 PID。
- 能够区分 Host CPU Capacity 与 Container CPU Limit。
- 无权限时返回明确状态。
- 不支持的能力不伪装成支持。
- 能够输出 JVM Capability Profile。

---

## 6. POC-03：JFR 文件解析验证

### 6.1 验证目标

验证 Rust 自研 JFR Parser 的格式兼容性、解析正确性和性能。

### 6.2 实验内容

实现：

1. JFR 文件头解析。
2. Chunk 解析。
3. Metadata 解析。
4. Constant Pool 解析。
5. Event Header 解析。
6. Event Payload 解析。
7. Timestamp 转换。
8. Thread 解析。
9. Stack Trace 解析。
10. Method 和 Class 信息解析。

### 6.3 测试数据

准备不同来源的 JFR：

- Java 8 可用的对应 JFR 格式。
- Java 11。
- Java 17。
- Java 21。
- Java 25。
- 不同事件配置。
- 多 Chunk 文件。
- 大文件。
- 不完整文件。
- 损坏文件。

注意：JFR 格式、事件类型和运行时功能与 JDK 版本相关，不能假设所有版本使用完全相同的格式能力。

### 6.4 对照方法

使用对应 JDK 版本的 JDK Flight Recorder 工具链或官方可用读取实现进行结果交叉验证。

对照：

- Chunk 数量。
- Event 数量。
- Event Type。
- Timestamp。
- Thread。
- Stack Trace。
- 关键事件字段。

### 6.5 通过条件

- 正常文件解析结果与对照结果一致。
- 不支持的事件能够明确标记。
- 损坏文件不会导致进程崩溃。
- 大文件能够流式解析。
- 解析结果保留原始来源信息。
- 事件时间语义正确。

### 6.6 失败处理

若完整自研解析范围超出首期预算：

- 仍保留统一 Parser 契约。
- 优先完成核心事件子集。
- 对非核心事件明确标记 Unsupported。
- 不将外部工具解析结果冒充为自研 Parser 结果。

---

## 7. POC-04：HPROF 文件解析验证

### 7.1 验证目标

验证 Rust 能否解析真实 HPROF 文件，为对象图、引用链和支配树提供可靠输入。

### 7.2 实验内容

实现：

- HPROF Header。
- Identifier Size。
- Record。
- Class Dump。
- Instance Dump。
- Object Array。
- Primitive Array。
- GC Root。
- Heap Dump Segment。
- Constant Pool。
- Class Loader 信息。

### 7.3 测试数据

至少建立以下数据集：

| 数据集 | 规模 |
|---|---|
| H0 | 小型 JVM 堆 |
| H1 | 数十万对象 |
| H2 | 百万级对象 |
| H3 | 千万级对象 |
| H4 | 超大对象图和复杂引用结构 |

具体规模应以实际生成数据的对象数量、文件大小和引用边数量记录，不能仅以文件大小代替复杂度。

### 7.4 关键实验

1. 不同 Identifier Size。
2. 多种 Record 类型。
3. 不完整 Record。
4. 超大 Array。
5. 重复对象引用。
6. 循环引用。
7. 多 GC Root。
8. 无法解析的类信息。
9. 文件截断。
10. 解析中断恢复。

### 7.5 通过条件

- 对象身份解析正确。
- 引用关系完整。
- GC Root 分类正确。
- 不因超大对象数组导致不可控内存分配。
- 能够报告不完整数据。
- 解析过程具备内存预算和进度信息。

### 7.6 特别约束

HPROF 是快照数据。

不得从 HPROF 单独推断：

- 对象历史分配次数。
- 对象的完整生命周期。
- 对象一定存在内存泄漏。
- 对象在某个历史时间点的分配调用栈。

---

## 8. POC-05：CPU Profile 解析验证

### 8.1 验证目标

验证不同 CPU Profile 数据源能否统一转换为 JPA Profile 模型。

### 8.2 输入来源

按优先级验证：

- async-profiler 输出。
- JFR Execution Sample。
- 其他可用的 Profile 文件格式。

### 8.3 实验内容

解析：

- Profile Session。
- Recording。
- Sample。
- Weight。
- Sample Type。
- Sampling Interval。
- Thread。
- Stack。
- Frame。
- Native Frame。
- Java Frame。
- Inline Frame。

### 8.4 关键语义

必须明确区分：

| 类型 | 语义 |
|---|---|
| CPU Sampling | 线程 CPU 执行时间相关采样 |
| Wall-clock Sampling | 墙钟时间维度采样 |
| Allocation Sampling | 分配活动采样 |
| Lock Sampling | 锁竞争采样 |
| Off-CPU Sampling | 非 CPU 执行期间的采样或跟踪 |

不同采集器的事件语义可能不同，不能只根据字段名称判断其含义。

### 8.5 通过条件

- 不同来源能映射到统一模型。
- Sample Weight 保留原始单位和解释方式。
- Sample Count 与 Invocation Count 严格区分。
- CPU Profile 与 Wall-clock Profile 不混用。
- Inline Frame 与物理栈帧能够区分。
- 丢样和采样偏差能够被记录。

---

## 9. POC-06：统一事件数据模型验证

### 9.1 验证目标

验证不同数据来源能否转换为统一事件模型，同时保留来源语义。

### 9.2 实验数据

至少包含：

- JFR Event。
- GC Event。
- Thread Event。
- CPU Sample。
- Allocation Sample。
- Method Event。
- Trace Span。
- JVM Internal Event。

### 9.3 统一事件结构

建议最小模型：

```rust
struct UnifiedEvent {
    event_id: EventId,
    event_type: EventType,
    source: DataSourceRef,
    timestamp: EventTimestamp,
    subject: Option<EntityRef>,
    payload: EventPayload,
    quality: DataQuality,
    provenance: Provenance,
}
```

该结构为概念示例，最终实现应根据事件数量、序列化性能和数据存储方式调整。

### 9.4 实验重点

- 事件身份。
- 事件时间。
- 采集时间。
- 来源。
- 精度。
- 时间不确定性。
- 线程关联。
- 方法关联。
- JVM 实例关联。
- Trace 关联。

### 9.5 通过条件

- 不同来源的数据能够进入统一查询体系。
- 原始来源可以追溯。
- 事件时间和采集时间不混淆。
- 关联关系具有依据和置信度。
- 无法关联的数据不会被强制关联。

---

## 10. POC-07：SQLite 与列式数据存储验证

### 10.1 验证目标

确定 SQLite 和列式存储的合理分工。

### 10.2 技术假设

SQLite 负责：

- JVM 实例元数据。
- 数据集元数据。
- 任务记录。
- 分析结果。
- 报告元数据。
- 索引目录。
- 关联关系和配置。

列式存储负责：

- 大规模 JFR 事件。
- Profile Sample。
- Trace Span。
- 大型时间序列。
- 需要批量扫描和聚合的事件数据。

HPROF 对象图可根据实验结果采用专用紧凑文件结构、内存映射或分块存储，不强制全部转为普通关系表。

### 10.3 对比方案

- SQLite。
- SQLite + Arrow。
- SQLite + Parquet。
- SQLite + 自定义分块文件。

### 10.4 实验场景

1. 小批量插入。
2. 大批量写入。
3. 时间范围查询。
4. Thread 过滤。
5. Method 过滤。
6. Trace 查询。
7. 多条件组合查询。
8. 并发读取。
9. 写入与查询并行。
10. 崩溃恢复。

### 10.5 指标

- 写入吞吐。
- 查询延迟。
- 文件大小。
- 内存峰值。
- CPU 使用率。
- 索引构建时间。
- 恢复时间。
- 数据完整性。

### 10.6 通过条件

形成明确的数据分类和存储选型：

- 哪些数据进入 SQLite。
- 哪些数据进入列式存储。
- 哪些数据采用专用文件结构。
- 哪些查询使用 SQLite。
- 哪些查询采用列式扫描。
- 如何维护跨存储一致性。

不能仅凭单次 Benchmark 决定最终存储架构。

---

## 11. POC-08：大规模数据处理验证

### 11.1 验证目标

验证系统处理大型 JVM 数据集时的内存、CPU、磁盘和恢复能力。

### 11.2 测试数据规模

| 等级 | 定义 |
|---|---|
| S0 | 小型开发数据 |
| S1 | 常规项目数据 |
| S2 | 大型应用数据 |
| S3 | 超大规模数据 |
| S4 | 压力和极限数据 |

每个等级必须分别记录：

- 原始文件大小。
- 记录数量。
- 对象数量。
- 引用边数量。
- Sample 数量。
- Span 数量。
- 线程数量。
- 方法数量。

### 11.3 实验内容

- 流式解析。
- 批量聚合。
- 内存预算。
- 临时文件。
- 磁盘溢写。
- 数据分区。
- 查询索引。
- 中断恢复。
- 并行分析。
- 资源竞争。

### 11.4 通过条件

- 不发生不可控内存增长。
- 超预算任务能够降级或拒绝。
- 长任务不阻塞交互。
- 数据中断后能够恢复或明确失败。
- 部分结果具有完整性标记。
- 结果可以追溯到输入数据。

---

## 12. POC-09：对象图与支配树验证

### 12.1 验证目标

验证对象图构建和 Dominator Tree 算法的正确性与可扩展性。

### 12.2 实验数据

构造：

- 单链引用。
- 树形引用。
- 多父节点。
- 循环引用。
- 大型数组。
- 多 GC Root。
- 多支配层级。
- 无法从 GC Root 到达的对象。
- 大量弱引用和特殊引用。

### 12.3 验证算法

- 对象节点构建。
- 引用边构建。
- Root Reachability。
- Immediate Dominator。
- Dominator Tree。
- Shallow Size。
- Retained Size。
- Reference Path。

### 12.4 对照方法

使用独立实现或成熟 Heap Analyzer 的结果交叉验证。

对照对象：

- 对象数量。
- 引用边数量。
- Root Reachability。
- Immediate Dominator。
- Retained Size。
- 关键引用路径。

### 12.5 通过条件

- 算法结果与已知测试图一致。
- Retained Size 计算正确。
- 循环引用不导致无限遍历。
- 大图处理符合资源预算。
- 无法解析的对象不会静默丢弃。

---

## 13. POC-10：Profile 聚合与火焰图验证

### 13.1 验证目标

验证 Profile 聚合算法、Self/Total 计算和火焰图数据模型。

### 13.2 实验数据

构造：

- 单线程 Profile。
- 多线程 Profile。
- 深调用栈。
- 递归调用。
- Native Frame。
- Inline Frame。
- 多种 Sample Weight。
- 丢样 Profile。
- 不同采样周期 Profile。

### 13.3 核心算法

- Stack Normalization。
- Stack Aggregation。
- Frame Aggregation。
- Self Weight。
- Total Weight。
- Self Percentage。
- Total Percentage。
- Flame Graph Tree。
- Differential Flame Graph。

### 13.4 验证约束

- 火焰图宽度表示聚合后的样本权重或估计量。
- 不同 Weight 语义不能无条件相加。
- 不同采样周期不能直接比较原始 Sample Count。
- CPU Profile 与 Wall-clock Profile 必须分开。
- 差分基线必须具有可比性。

### 13.5 通过条件

使用人工构造的已知调用栈数据验证聚合结果，确保 Self 和 Total 指标符合预期。

---

## 14. POC-11：GC 与线程分析验证

### 14.1 GC 验证

验证：

- GC 周期识别。
- Pause 识别。
- Heap Before / After。
- GC Cause。
- Collector。
- Young / Old / Mixed / Full GC。
- Allocation Rate。
- Promotion Rate。
- GC Overhead。

对不同 JDK 和 GC 算法分别建立测试数据。

### 14.2 线程验证

验证：

- 线程身份。
- 线程状态。
- 线程生命周期。
- 线程等待。
- Monitor。
- Synchronizer。
- 锁拥有关系。
- 死锁候选。

### 14.3 虚拟线程验证

重点测试：

- Virtual Thread。
- Carrier Thread。
- Mount。
- Unmount。
- Pinning。
- 线程池与虚拟线程的关系。
- 线程身份变化。

### 14.4 通过条件

- 线程状态语义正确。
- RUNNABLE 不被直接解释为 CPU 正在执行。
- 死锁检测具有等待环证据。
- 虚拟线程和 Carrier Thread 不混淆。
- GC Pause 与请求延迟的关系保持证据化表达。

---

## 15. POC-12：Trace 关联分析验证

### 15.1 验证目标

验证 Trace/Span 与 JVM 内部性能数据的关联能力。

### 15.2 实验场景

构造一个包含以下组件的测试应用：

- HTTP Server。
- HTTP Client。
- Executor。
- CompletableFuture。
- ForkJoinPool。
- 数据库访问模拟。
- 消息处理模拟。
- 虚拟线程任务。

### 15.3 关联数据

- Trace ID。
- Span ID。
- Parent Span ID。
- Thread ID。
- Method Identity。
- JVM Instance。
- Event Timestamp。
- CPU Profile。
- GC Event。
- Lock Event。

### 15.4 关联策略

分别验证：

1. 明确上下文传播。
2. 线程关联。
3. 方法插桩关联。
4. 时间窗口关联。
5. 多证据关联。
6. 缺失上下文的降级关联。

### 15.5 通过条件

- 已观测关联和推断关联明确区分。
- 不将时间重叠当成调用关系。
- 线程池复用不会造成跨请求错误归属。
- 异步执行上下文可以被追踪。
- 缺失 Span 不会被伪造。

---

## 16. POC-13：JVM 在线采集验证

### 16.1 验证目标

确认 JPA 能够安全连接 JVM 并获取运行时性能数据。

### 16.2 实验内容

- Process Discovery。
- JMX。
- JFR Recording。
- Attach。
- Thread Dump。
- Heap Dump。
- CPU Profiler。
- JVM Capability Detection。

### 16.3 测试环境

覆盖：

- Java 8。
- Java 11。
- Java 17。
- Java 21。
- Java 25。

以 HotSpot 为首期重点。

### 16.4 测试结果

每项能力输出：

- SUPPORTED。
- PARTIALLY_SUPPORTED。
- UNSUPPORTED。
- UNAVAILABLE。
- PERMISSION_DENIED。
- NOT_DETECTED。
- UNKNOWN。

### 16.5 通过条件

- 在线采集不依赖单一 JDK 版本。
- 权限失败可识别。
- 采集失败不破坏目标 JVM。
- 采集任务可停止。
- 采集结果保留来源和环境信息。

---

## 17. POC-14：在线诊断安全与开销验证

### 17.1 验证目标

验证在线诊断对目标 JVM 和宿主环境的影响。

### 17.2 实验设计

使用相同 JVM 应用和工作负载执行对照实验：

- A：不启用诊断。
- B：启用低开销监控。
- C：启用 JFR。
- D：启用 CPU Profiler。
- E：启用动态方法追踪。
- F：执行 Thread Dump。
- G：执行 Heap Dump。

### 17.3 测量指标

- CPU Usage。
- CPU Time。
- Allocation Rate。
- Heap Usage。
- GC Frequency。
- GC Pause。
- Throughput。
- Request Latency。
- P50/P95/P99。
- JVM Process Memory。
- 文件 I/O。
- 诊断操作持续时间。

### 17.4 实验原则

- 固定应用版本。
- 固定工作负载。
- 固定 JVM 参数。
- 进行预热。
- 重复实验。
- 记录系统环境。
- 记录诊断工具版本。
- 分析采集前后变化。

### 17.5 安全实验

验证：

- 未授权操作拒绝。
- 超预算操作拒绝。
- 用户取消。
- 任务超时。
- JVM 连接断开。
- 磁盘空间不足。
- 进程退出。
- 诊断失败恢复。

### 17.6 通过条件

必须形成各诊断方式的开销画像和安全策略。

不得在没有测量结果的情况下宣称某种诊断方式适合所有生产环境。

---

## 18. POC-15：egui 大数据可视化验证

### 18.1 验证目标

确认 egui/eframe 能够承担 JPA 桌面端核心分析交互。

### 18.2 验证页面

- JVM Overview。
- Timeline。
- Flame Graph。
- Thread List。
- Trace Waterfall。
- Object Graph。
- Dominator Tree。
- Performance Findings。

### 18.3 性能验证

测试：

- 大型列表。
- 数十万级时间线事件。
- 大规模火焰图节点。
- 大型对象图的局部视图。
- Trace 多层级树。
- 快速过滤和搜索。
- 页面切换。
- 后台数据加载。

以上数据量是实验目标，具体通过门槛应结合目标硬件确定。

### 18.4 关键技术

验证：

- Virtualization。
- Lazy Loading。
- Incremental Rendering。
- Viewport Filtering。
- Background Computation。
- Selection Model。
- Interaction State。
- Graph Layout。
- Cache。

### 18.5 通过条件

- 大数据不要求一次性渲染全部节点。
- UI 不执行大型分析算法。
- 后台任务不会长期阻塞界面。
- 数据查询与视图状态分离。
- 页面能够处理部分结果和加载失败。

### 18.6 失败处理

若某些超大图形不适合直接使用 egui 绘制，可采用：

- 分层聚合。
- 局部展开。
- 视口渲染。
- 自定义绘制。
- 专用图形渲染方案。

不得因为 UI 技术限制而丢失分析数据。

---

## 19. POC-16：CLI 与 Agent Skill 集成验证

### 19.1 验证目标

验证核心能力是否可以稳定地以 CLI 和 Agent Skill 方式调用。

### 19.2 CLI 实验

验证：

- 参数解析。
- 非交互模式。
- JSON 输出。
- Markdown 输出。
- Exit Code。
- 大型任务。
- 任务取消。
- 标准输出和错误输出分离。

### 19.3 Skill 实验

验证：

- Skill Manifest。
- 输入 Schema。
- 输出 Schema。
- Capability。
- Tool Invocation。
- 权限要求。
- 超时。
- 任务状态。
- 证据引用。

### 19.4 安全验证

Agent 不得：

- 直接访问任意文件。
- 任意执行系统命令。
- 绕过诊断授权。
- 修改未经授权的基线。
- 将推断伪装成观测事实。

### 19.5 通过条件

同一业务用例能够通过 Desktop、CLI 和 Skill 入口调用，结果语义保持一致。

---

## 20. POC-17：综合诊断与证据分析验证

### 20.1 验证目标

验证多领域数据能否形成可信的性能诊断结论。

### 20.2 故障场景

至少准备：

1. CPU 热点。
2. 高频 GC。
3. 内存保留异常。
4. 锁竞争。
5. 线程池饱和。
6. 请求尾延迟升高。
7. 方法调用开销增加。
8. Trace 下游依赖延迟。
9. Safepoint 时间异常。
10. 多因素混合故障。
11. 无明确根因的负样本。

### 20.3 诊断流程

```text
输入数据
   |
   v
数据质量检查
   |
   v
异常检测
   |
   v
Finding 汇总
   |
   v
Evidence 关联
   |
   v
Hypothesis 生成
   |
   v
支持证据 / 反证
   |
   v
根因候选排序
   |
   v
诊断结论
   |
   v
验证计划
```

### 20.4 评价指标

- Precision。
- Recall。
- F1。
- False Positive Rate。
- False Negative Rate。
- Top-K Accuracy。
- Confidence Calibration。
- Evidence Completeness。
- Explanation Traceability。

### 20.5 通过条件

- 诊断结论有可追溯证据。
- 反证和替代解释能够表达。
- 不确定时允许 UNKNOWN。
- 多根因场景能够表达多个候选。
- Agent 不能代替确定性分析结果。
- 根因排序能够说明主要依据。

---

## 21. POC-18：跨平台兼容验证

### 21.1 验证目标

验证核心 Rust 工程、Desktop 和 CLI 的跨平台可行性。

### 21.2 平台矩阵

| 操作系统 | x86_64 | ARM64 |
|---|---|---|
| Windows | 必测 | 后续评估 |
| macOS | 必测 | 必测 |
| Linux | 必测 | 必测 |

### 21.3 验证范围

- Cargo 构建。
- SQLite。
- 文件系统。
- 文件锁。
- 外部进程管理。
- JVM 进程发现。
- Attach。
- Desktop 渲染。
- CLI 输出。
- 安装包。
- 升级。

### 21.4 通过条件

- 核心分析引擎不依赖平台专属实现。
- 平台差异有明确适配层。
- 关键功能支持情况有矩阵记录。
- 不支持的能力明确降级。

---

## 22. PoC 通用实验报告

每个 PoC 必须生成统一实验报告。

### 22.1 报告结构

```markdown
# PoC 实验报告

## 1. 基本信息
- PoC ID
- 实验名称
- 执行版本
- 执行时间
- 负责人

## 2. 技术假设

## 3. 实验目标

## 4. 实验环境

## 5. 实验数据

## 6. 实验方法

## 7. 实验参数

## 8. 实验结果

## 9. 性能数据

## 10. 正确性验证

## 11. 资源消耗

## 12. 已知限制

## 13. 风险分析

## 14. 备选方案

## 15. 结论

## 16. 架构决策建议
```

### 22.2 结论分类

| 结论 | 说明 |
|---|---|
| PASS | 满足验证目标 |
| PASS_WITH_LIMITATIONS | 满足主要目标，但存在限制 |
| CONDITIONAL | 满足条件后可采用 |
| FAIL | 未满足关键目标 |
| INCONCLUSIVE | 实验数据不足，不能判断 |
| DEFERRED | 暂缓验证 |

### 22.3 证据要求

报告必须附带：

- 原始实验数据。
- 测试日志。
- Benchmark 结果。
- 测试样本。
- 环境指纹。
- 执行脚本。
- 关键代码版本。

---

## 23. 技术决策管理

### 23.1 架构决策记录

影响核心架构的 PoC 必须形成 ADR。

建议编号：

`JPA-ADR-{序号}`

记录：

- 决策背景。
- 待解决问题。
- 可选方案。
- 实验结果。
- 最终选择。
- 选择理由。
- 负面影响。
- 替代路径。
- 决策状态。

### 23.2 决策状态

- PROPOSED。
- ACCEPTED。
- REJECTED。
- SUPERSEDED。
- DEPRECATED。

### 23.3 不得提前固化的事项

以下事项必须由 PoC 结果决定：

1. SQLite 与列式存储的具体分工。
2. HPROF 对象图的内部存储结构。
3. 大规模 Profile 的索引方式。
4. Trace 的存储与查询策略。
5. CPU Worker Pool 的实现参数。
6. egui 大型图形的渲染策略。
7. 外部 Profiler 的集成边界。
8. 多平台 Attach 的具体实现。

---

## 24. PoC 验收门禁

### 24.1 架构门禁

以下 PoC 未通过，不得固化对应技术架构：

- POC-01。
- POC-03。
- POC-04。
- POC-05。
- POC-06。
- POC-07。
- POC-09。
- POC-14。
- POC-15。

### 24.2 MVP 门禁

进入 JVM 离线分析 MVP 正式开发前，至少完成：

- POC-01。
- POC-02。
- POC-03。
- POC-06。
- POC-07。
- POC-08。
- POC-11。
- POC-15。

### 24.3 深度分析门禁

进入完整性能分析阶段前，完成：

- POC-04。
- POC-05。
- POC-09。
- POC-10。
- POC-12。

### 24.4 在线诊断门禁

进入生产环境在线诊断能力开发前，完成：

- POC-02。
- POC-13。
- POC-14。
- POC-18。

### 24.5 Agent 门禁

进入 Agent 自动化诊断前，完成：

- POC-16。
- POC-17。

---

## 25. 首轮 PoC 实施顺序

建议采用以下顺序：

| 顺序 | PoC | 原因 |
|---|---|---|
| 1 | POC-01 | 验证基础工程 |
| 2 | POC-02 | 验证 JVM 环境识别 |
| 3 | POC-06 | 确定统一数据语义 |
| 4 | POC-03 | 验证 JFR 数据入口 |
| 5 | POC-05 | 验证 CPU Profile 数据入口 |
| 6 | POC-07 | 确定存储方案 |
| 7 | POC-08 | 验证大数据处理 |
| 8 | POC-15 | 验证 Desktop 技术路线 |
| 9 | POC-04 | 验证 Heap Dump 数据入口 |
| 10 | POC-09 | 验证对象图核心算法 |
| 11 | POC-10 | 验证火焰图算法 |
| 12 | POC-11 | 验证 GC 和线程分析 |
| 13 | POC-12 | 验证 Trace 关联 |
| 14 | POC-13 | 验证在线采集 |
| 15 | POC-14 | 验证诊断开销与安全 |
| 16 | POC-16 | 验证 Agent 接口 |
| 17 | POC-17 | 验证综合诊断 |
| 18 | POC-18 | 验证跨平台 |

该顺序不是严格串行执行计划。独立实验可以并行，但不能跳过强依赖和架构门禁。

---

## 26. 本规范验收标准

1. 所有 T0 技术风险均有明确验证计划。
2. 每项 PoC 均有实验目标和通过条件。
3. 实验数据来源可追溯。
4. 测量结果可复现。
5. 关键算法有独立正确性验证。
6. 大数据场景有资源预算。
7. 在线诊断有安全和开销验证。
8. Desktop 有大数据交互验证。
9. 技术失败有备选方案。
10. 架构决策由实验结果支撑。
11. 未验证的技术假设不会被写成确定性架构约束。

---

## 27. 实施结论

JPA 的技术路线必须建立在真实 JVM 数据、可复现的工程实验和可量化的性能结果之上。

首轮 PoC 的核心目标不是构建一个功能丰富的演示系统，而是回答几个决定项目成败的问题：

1. Rust 能否高效处理 JVM 大规模性能数据？
2. 自研 Parser 能否准确解析核心 JVM 数据格式？
3. 统一数据模型能否支撑跨领域分析？
4. SQLite 与列式文件能否形成合理的存储架构？
5. 对象图、Profile 和 Trace 分析能否达到可接受的性能？
6. egui 能否提供大型性能数据的专业交互？
7. 在线诊断能否在安全边界内工作？
8. 根因分析能否建立在可信证据之上？

**只有经过验证的技术方案，才能进入正式架构；只有通过正确性、性能和安全验证的实现，才能进入产品交付。**