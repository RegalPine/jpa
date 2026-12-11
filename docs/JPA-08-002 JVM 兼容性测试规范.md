# JPA-08-002 JVM 兼容性测试规范

- **规范编号**：JPA-08-002
- **规范名称**：JVM 兼容性测试规范
- **所属系列**：JPA-08 测试与验证
- **版本**：V1.0
- **状态**：初稿
- **适用产品**：Java/JVM 性能分析与运行时诊断平台
- **技术基础**：Rust、egui / eframe、CLI、Agent Skill、SQLite
- **核心目标**：验证产品在不同 JVM 版本、发行版、操作系统、CPU 架构和运行环境中的功能兼容性

---

## 1. 概述

### 1.1 编写目的

建立统一的 JVM 兼容性测试体系，验证产品对不同 Java 运行时环境的发现、连接、采集、解析、分析和诊断能力。

重点解决：

1. 不同 Java 版本的兼容性。
2. 不同 JDK 发行版的兼容性。
3. 不同 HotSpot 实现版本的行为差异。
4. 不同 GC 算法的事件兼容性。
5. JMX、JFR、Attach 等管理和诊断接口兼容性。
6. JVMTI 与 Native Agent 兼容性。
7. HPROF 和 GC Log 格式兼容性。
8. Java 8 至 Java 25 的语言和运行时演进影响。
9. 虚拟线程和结构化并发相关运行时行为。
10. 容器化 JVM 的兼容性。
11. 不同操作系统和 CPU 架构的兼容性。
12. 不支持和部分支持能力的正确降级。

### 1.2 兼容性目标

| 目标 | 说明 |
|---|---|
| JVM Discovery | JVM 实例发现兼容 |
| Runtime Identification | 运行时信息识别兼容 |
| Attach Compatibility | Attach 能力兼容 |
| JMX Compatibility | JMX 监控兼容 |
| JFR Compatibility | JFR 采集和解析兼容 |
| JVMTI Compatibility | JVMTI Agent 兼容 |
| HPROF Compatibility | Heap Dump 解析兼容 |
| GC Log Compatibility | GC 日志解析兼容 |
| Profiler Compatibility | CPU Profiling 兼容 |
| Thread Compatibility | 线程模型兼容 |
| Virtual Thread Compatibility | 虚拟线程兼容 |
| Container Compatibility | 容器运行环境兼容 |

### 1.3 兼容性原则

1. Java 版本与 JDK 发行版必须分别测试。
2. JVM 版本相同不意味着诊断能力完全相同。
3. JVM 参数、模块系统和安全策略会影响工具能力。
4. 不同 JVM 实现不能默认共享 HotSpot 内部机制。
5. 不支持的能力必须明确标记。
6. 部分支持必须提供能力边界。
7. 解析器必须处理历史格式和版本变化。
8. 原始文件不能因版本不兼容而被破坏。
9. 兼容性测试必须覆盖正常和异常场景。
10. 兼容性结论必须具有实际运行环境证据。

---

## 2. JVM 兼容性总体模型

### 2.1 兼容性维度

```mermaid
flowchart TB
    ROOT["JVM Compatibility"]
    VERSION["Java Version"]
    VENDOR["JDK Vendor"]
    IMPL["JVM Implementation"]
    OS["Operating System"]
    ARCH["CPU Architecture"]
    GC["GC Implementation"]
    FEATURE["Runtime Features"]
    INTERFACE["Diagnostic Interfaces"]
    CONTAINER["Container Environment"]

    ROOT --> VERSION
    ROOT --> VENDOR
    ROOT --> IMPL
    ROOT --> OS
    ROOT --> ARCH
    ROOT --> GC
    ROOT --> FEATURE
    ROOT --> INTERFACE
    ROOT --> CONTAINER
```

### 2.2 兼容性对象

| 对象 | 说明 |
|---|---|
| JVM Runtime | JVM 运行时 |
| JDK Distribution | JDK 发行版 |
| Java Version | Java 版本 |
| JVM Implementation | JVM 实现 |
| GC Algorithm | 垃圾收集算法 |
| Diagnostic Interface | 诊断接口 |
| Native Agent | 原生 Agent |
| Runtime Feature | 运行时功能 |
| OS Environment | 操作系统环境 |
| Container Runtime | 容器运行环境 |

### 2.3 兼容性层次

分为：

- Runtime Compatibility。
- Discovery Compatibility。
- Collection Compatibility。
- Parsing Compatibility。
- Analysis Compatibility。
- Diagnostic Compatibility。
- Visualization Compatibility。
- Agent Tool Compatibility。

某一层兼容不代表全部层兼容。

例如，某个版本可以成功解析 JFR 文件，但不一定支持对该 JVM 进行在线 JFR 录制。

---

## 3. Java 版本兼容矩阵

### 3.1 目标 Java 版本

首期重点覆盖：

| Java 版本 | 级别 | 说明 |
|---|---|---|
| Java 8 | P0 | 历史和企业存量环境 |
| Java 11 | P0 | LTS 版本 |
| Java 17 | P0 | LTS 版本 |
| Java 21 | P0 | LTS 及虚拟线程 |
| Java 25 | P0 | 新一代 LTS 版本 |

其他版本根据实际用户环境逐步增加。

### 3.2 版本测试要求

每个目标版本必须验证：

- JVM 启动。
- JVM 进程发现。
- JMX 连接。
- Attach。
- JFR。
- Thread Dump。
- Heap Dump。
- GC Log。
- CPU Profiling。
- JVM 参数读取。
- 类加载事件。
- JIT 事件。
- 线程分析。
- 方法分析。

### 3.3 Java 版本差异测试

重点检查：

- JDK 模块系统。
- 内部 API 访问限制。
- Attach API。
- JFR API。
- JVM TI 版本。
- GC Log 格式。
- Thread Dump 格式。
- HPROF 兼容性。
- Native Library ABI。
- 虚拟线程能力。
- JVM 参数变化。

### 3.4 Java 8 兼容性

Java 8 测试重点：

1. 传统平台线程。
2. PermGen 已移除后的 Metaspace。
3. JMX。
4. JFR 可用性及发行版差异。
5. Attach。
6. HPROF。
7. GC Log 旧格式。
8. HotSpot Diagnostic Options。
9. JVMTI。
10. C1/C2 和 Tiered Compilation。

必须注意：不同 Java 8 发行版和更新版本的 JFR 能力可能不同，不能仅依据 Java 主版本推断功能可用。

### 3.5 Java 11 兼容性

重点验证：

- 模块系统限制。
- JFR 正式可用性。
- JMX。
- Attach。
- Unified Logging。
- GC Log 格式变化。
- ZGC 等可选 GC 能力。
- Native Agent 加载。
- 类加载和 JIT 事件。

### 3.6 Java 17 兼容性

重点验证：

- 强封装行为。
- 模块访问限制。
- JFR 事件。
- Unified Logging。
- G1、ZGC、Shenandoah 的实际支持情况。
- Native Agent。
- ClassLoader。
- JIT 和 Deoptimization。
- Thread Dump 格式。

### 3.7 Java 21 兼容性

重点验证：

- Virtual Threads。
- Carrier Threads。
- Mount / Unmount。
- JFR 虚拟线程事件。
- Thread Dump 新格式。
- 线程池与虚拟线程交互。
- JFR。
- ZGC。
- G1。
- Shenandoah。
- Attach。
- JVMTI。

必须验证虚拟线程的逻辑身份和载体线程身份不能混淆。

### 3.8 Java 25 兼容性

重点验证：

- 虚拟线程行为。
- JFR 事件变化。
- Thread Dump。
- GC 实现和日志变化。
- JVM 内部事件。
- JIT 和 Code Cache。
- Native Agent。
- Attach。
- JMX。
- 模块访问限制。

Java 25 的具体功能必须依据实际构建和发行版能力探测，不能仅凭版本号假定所有功能存在。

---

## 4. JDK 发行版兼容性

### 4.1 目标发行版

首期建议覆盖：

| 发行版 | 优先级 |
|---|---|
| OpenJDK | P0 |
| Eclipse Temurin | P0 |
| Oracle JDK | P0 |
| Amazon Corretto | P1 |
| Azul Zulu | P1 |
| Microsoft Build of OpenJDK | P1 |
| BellSoft Liberica | P2 |

### 4.2 发行版差异

需要验证：

- JVM Vendor。
- JVM Name。
- Runtime Version。
- Build Number。
- JFR 可用性。
- GC 支持。
- JVM 参数。
- Attach 行为。
- Native Library。
- 安全策略。
- 工具组件分布。

### 4.3 发行版识别

不能仅通过可执行文件路径判断发行版。

应综合使用：

- `java -version`。
- System Properties。
- JVM Runtime MXBean。
- JVM Vendor 信息。
- 运行时文件信息。
- 实际功能探测。

### 4.4 兼容性记录

每次测试必须保存完整发行版信息，包括具体更新版本和构建号。

---

## 5. JVM 实现兼容性

### 5.1 JVM 实现分类

产品首期以 HotSpot 为主要支持对象。

其他 JVM 实现需要独立评估：

- OpenJ9。
- GraalVM。
- 其他符合 JVM 规范的实现。

### 5.2 HotSpot 兼容性

HotSpot 重点覆盖：

- JVM TI。
- JFR。
- JMX。
- Attach。
- GC。
- JIT。
- Safepoint。
- VM Operation。
- Class Loading。
- Code Cache。

### 5.3 OpenJ9 兼容性

OpenJ9 不得默认视为 HotSpot。

必须独立验证：

- JVM 发现。
- JMX。
- GC 日志。
- Heap Dump。
- JIT 事件。
- Native Agent。
- 线程信息。
- 性能指标。

HotSpot 专有事件和内部机制分析应明确标记为不支持或有限支持。

### 5.4 GraalVM 兼容性

需要区分：

- GraalVM JDK 模式。
- JVMCI。
- Graal Compiler。
- Native Image。

GraalVM Native Image 不应自动归类为普通 HotSpot JVM。

对 Native Image 的支持必须作为独立兼容性能力评估。

---

## 6. 操作系统和 CPU 架构兼容性

### 6.1 操作系统矩阵

| 操作系统 | 优先级 |
|---|---|
| Windows | P0 |
| macOS | P0 |
| Linux | P0 |

### 6.2 CPU 架构

| 架构 | 优先级 |
|---|---|
| x86_64 | P0 |
| ARM64 / AArch64 | P0 |

### 6.3 Windows 测试

重点验证：

- JVM 进程发现。
- 进程权限。
- Attach。
- DLL 加载。
- Native Agent。
- 线程信息。
- 文件锁。
- 进程退出处理。
- 安装目录和动态库路径。

### 6.4 macOS 测试

重点验证：

- arm64。
- x86_64。
- Rosetta 运行环境。
- 进程权限。
- Attach。
- 动态库加载。
- Code Signing。
- Hardened Runtime。
- JVM 进程发现。

必须验证产品架构和目标 JVM 架构是否兼容。

### 6.5 Linux 测试

重点验证：

- glibc。
- musl。
- 动态链接库。
- ptrace 限制。
- Attach 权限。
- procfs。
- 容器 PID Namespace。
- Linux Capabilities。
- Seccomp。
- SELinux。
- AppArmor。

### 6.6 跨架构兼容

必须测试：

- JVM 与分析工具同架构。
- JVM 与分析工具不同架构。
- Native Profiler 架构不匹配。
- 动态库缺失。
- ABI 不兼容。

对于无法跨架构执行的 Native Component，应明确降级，不得尝试不安全加载。

---

## 7. GC 算法兼容性

### 7.1 GC 覆盖范围

重点验证：

- Serial GC。
- Parallel GC。
- G1 GC。
- ZGC。
- Shenandoah GC。
- Epsilon GC。

实际支持范围应依据具体 JVM 版本和发行版确认。

### 7.2 GC 功能测试

每种 GC 必须验证：

- GC 事件识别。
- GC 类型识别。
- GC Cause。
- Pause Duration。
- Heap Before。
- Heap After。
- Concurrent Phase。
- GC Frequency。
- Allocation Rate。
- GC Log 解析。
- GC 时间线。

### 7.3 GC Log 格式

至少覆盖：

- Java 8 传统 GC 日志。
- Java 9 之后 Unified Logging。
- 不同 GC 算法的日志格式。
- 不同版本的日志字段变化。
- 日志轮转。
- 多文件日志。
- 不完整日志。
- 时间戳变化。

### 7.4 GC 能力降级

当目标 JVM 不支持特定事件时：

- 保留可用指标。
- 标记缺失事件。
- 明确分析范围。
- 不生成不存在的事件。
- 不将其他事件错误映射为目标事件。

---

## 8. JMX 兼容性测试

### 8.1 测试范围

- Local JMX。
- Remote JMX。
- Platform MBean Server。
- Runtime MXBean。
- Memory MXBean。
- GarbageCollectorMXBean。
- ThreadMXBean。
- ClassLoadingMXBean。
- OperatingSystemMXBean。

### 8.2 测试场景

1. JMX 正常连接。
2. JMX 端口不可用。
3. JMX 认证失败。
4. JMX TLS 配置。
5. MBean 缺失。
6. MBean 属性缺失。
7. 属性返回 null。
8. 属性类型变化。
9. JVM 连接中断。
10. 高并发查询。

### 8.3 版本差异

不同 JDK 版本的 MBean 属性可能存在变化。

测试必须检查：

- ObjectName。
- Attribute Name。
- Attribute Type。
- CompositeData。
- TabularData。
- Nullability。
- 单位。
- 统计语义。

### 8.4 验收标准

不存在的 MBean 或属性必须明确标记为不可用。

不能将缺失值默认为零。

---

## 9. Attach 兼容性测试

### 9.1 测试范围

- JVM Attach。
- Virtual Machine Discovery。
- Agent Loading。
- Diagnostic Command。
- JFR 启动与停止。
- Heap Dump。
- Thread Dump。
- Attach Detach。

### 9.2 测试场景

| 场景 | 预期结果 |
|---|---|
| 同用户 Attach | 按 JVM 支持情况成功 |
| 不同用户 Attach | 按权限拒绝或成功 |
| Attach Listener 未启动 | 正确处理启动或失败 |
| JVM 已退出 | 明确报告 |
| Attach 超时 | 正确超时 |
| Attach 权限不足 | 明确拒绝 |
| 容器 PID Namespace | 正确识别限制 |
| Attach 禁用 | 明确报告不支持 |
| Agent 加载失败 | 清理资源并记录错误 |
| 重复 Attach | 生命周期处理正确 |

### 9.3 Java 版本差异

需要关注：

- Attach API 所在模块。
- Attach Listener 行为。
- `jdk.attach` 模块。
- JVM 启动参数。
- `-XX:+DisableAttachMechanism`。
- 动态 Agent 加载限制。
- 发行版策略差异。

### 9.4 安全验证

必须验证：

- 目标进程身份。
- 当前用户权限。
- 目标 JVM 权限。
- 操作授权。
- Agent 路径。
- Agent 签名和完整性。
- 操作审计。

---

## 10. JFR 兼容性测试

### 10.1 测试范围

- JFR API。
- JFR Recording。
- Recording 生命周期。
- Event Metadata。
- Event Types。
- Event Fields。
- Stack Trace。
- Thread Metadata。
- Allocation Events。
- GC Events。
- JIT Events。
- File Export。
- JFR File Parsing。

### 10.2 测试场景

1. JFR 可用性检测。
2. 启动 Recording。
3. 停止 Recording。
4. 导出 JFR 文件。
5. 读取 Event Metadata。
6. 读取不同事件。
7. 解析线程信息。
8. 解析方法栈。
9. 解析 GC 事件。
10. 解析分配事件。
11. 解析损坏文件。
12. 解析不同版本文件。

### 10.3 JFR 版本兼容

必须保存：

- JVM Version。
- JFR File Version。
- Event Schema。
- Event Metadata。
- Producer。
- Recording Configuration。

### 10.4 事件兼容性

不同 JDK 版本的事件名称、字段和可用性可能发生变化。

解析器应通过事件元数据识别字段，不得依赖固定字段顺序。

### 10.5 验收标准

对于未知事件，应允许安全跳过或保留原始字段信息。

不能因为新增事件导致整个文件解析失败。

---

## 11. JVMTI 与 Native Agent 兼容性

### 11.1 测试范围

- JVMTI Version。
- Agent_OnLoad。
- Agent_OnAttach。
- Agent_OnUnload。
- Capability。
- Event Callback。
- Thread Events。
- Class Events。
- Method Events。
- Allocation Events。
- Monitor Events。
- Native Library Loading。

### 11.2 测试场景

- 启动时加载 Agent。
- 运行时 Attach Agent。
- Agent 初始化失败。
- Agent 卸载。
- Capability 不支持。
- 事件订阅失败。
- 回调异常。
- JVM 退出。
- 多 Agent 共存。
- Agent 与 JVM 版本不匹配。

### 11.3 Capability 验证

必须根据实际 JVMTI Capability 探测结果判断支持能力。

不得假设所有 JVM 都支持全部 JVMTI 功能。

### 11.4 兼容性风险

重点关注：

- ABI。
- 线程安全。
- 回调时机。
- JVM 生命周期。
- Native Memory。
- 回调执行开销。
- JVM 崩溃风险。

### 11.5 验收标准

Agent 初始化失败不能导致分析工具自身崩溃。

Agent 对目标 JVM 的影响必须经过独立开销验证。

---

## 12. HPROF 兼容性测试

### 12.1 测试范围

- HPROF Header。
- Identifier Size。
- Heap Dump Records。
- Class Dump。
- Instance Dump。
- Object Array Dump。
- Primitive Array Dump。
- GC Root。
- Heap Segment。
- String。
- ClassLoader。

### 12.2 测试场景

1. 不同 JDK 版本生成的 HPROF。
2. 不同操作系统生成的 HPROF。
3. 不同对象数量。
4. 不同 Identifier Size。
5. 大型 Heap Dump。
6. 多个 Heap Segment。
7. 损坏记录。
8. 截断文件。
9. 未知 Record。
10. 非法对象引用。

### 12.3 兼容性要求

- 支持格式版本必须明确。
- Identifier Size 必须正确识别。
- 对象 ID 不得被截断。
- 未知记录必须安全处理。
- 对象引用必须经过有效性检查。
- 文件损坏必须报告位置和原因。

### 12.4 验收标准

不同版本生成的有效 HPROF 应根据格式能力正确解析。

无法解析的记录不得被静默伪造。

---

## 13. Thread Dump 兼容性测试

### 13.1 测试范围

- Java 线程快照。
- Thread Name。
- Thread ID。
- Native ID。
- Thread State。
- Stack Trace。
- Lock Information。
- Monitor Information。
- Synchronizer Information。
- Virtual Thread Information。

### 13.2 测试场景

- Java 8 Thread Dump。
- Java 11 Thread Dump。
- Java 17 Thread Dump。
- Java 21 Thread Dump。
- Java 25 Thread Dump。
- 不同 GC 线程。
- JVM 内部线程。
- 平台线程。
- 虚拟线程。
- 多线程快照。

### 13.3 格式差异

必须考虑：

- 线程头部格式变化。
- 线程 ID 表示变化。
- 线程状态表示。
- 锁信息变化。
- 虚拟线程输出格式。
- 多线程快照结构。

### 13.4 虚拟线程

Java 21 及后续目标版本应重点验证：

- 虚拟线程身份。
- 虚拟线程状态。
- Carrier Thread。
- Mount / Unmount。
- Pinning 相关信息。
- 虚拟线程栈信息。
- 大量虚拟线程的快照处理。

不得将虚拟线程数量直接解释为平台线程数量。

---

## 14. CPU Profiler 兼容性测试

### 14.1 测试范围

- JVM 版本。
- CPU 架构。
- Native Profiler。
- Async Sampling。
- Perf Events。
- Stack Walking。
- Symbol Resolution。
- JIT Symbols。
- Java Frame。
- Native Frame。

### 14.2 测试场景

- Java 8 CPU Profiling。
- Java 11 CPU Profiling。
- Java 17 CPU Profiling。
- Java 21 CPU Profiling。
- Java 25 CPU Profiling。
- x86_64。
- ARM64。
- 容器环境。
- 权限受限环境。
- 高 CPU 负载。
- 线程频繁创建和退出。

### 14.3 栈解析

必须验证：

- Java Frame。
- Native Frame。
- JVM Internal Frame。
- JIT Compiled Frame。
- Inlined Frame。
- Unknown Frame。

### 14.4 降级策略

当 Perf Events、符号或 Native Profiler 不可用时，应明确提供可用替代能力。

不得将不完整 Profile 标记为完整 CPU Profile。

### 14.5 验收标准

必须分别验证采样能力、栈恢复能力和符号解析能力。

三者不能合并为一个笼统的支持状态。

---

## 15. Java 语言与运行时特性兼容性

### 15.1 测试目标

验证不同 Java 语言和运行时特性对性能分析能力的影响。

### 15.2 特性范围

- Lambda。
- Stream。
- Reflection。
- Dynamic Proxy。
- Method Handle。
- CompletableFuture。
- ForkJoinPool。
- Executor。
- ClassLoader。
- JNI。
- Virtual Threads。
- Structured Concurrency。
- Pattern Matching。
- Records。

### 15.3 方法身份兼容性

必须验证：

- Lambda 生成类。
- 动态代理类。
- 反射调用。
- Method Handle。
- 合成方法。
- Bridge Method。
- Native Method。
- JIT 内联方法。

### 15.4 异步执行兼容性

验证：

- CompletableFuture。
- ForkJoinPool。
- ExecutorService。
- ScheduledExecutorService。
- Reactive Pipeline。
- Virtual Thread。

应区分任务提交、任务执行和任务完成的时间语义。

### 15.5 验收标准

方法和调用链分析不得因为异步执行或动态生成类而产生虚假的父子调用关系。

---

## 16. 容器环境兼容性

### 16.1 容器类型

覆盖：

- Docker。
- Kubernetes。
- Pod。
- Container Runtime。
- Linux Namespace。
- cgroups。

### 16.2 资源限制

验证：

- CPU Quota。
- CPU Period。
- CPU Shares 或 Weight。
- Memory Limit。
- Memory Usage。
- PID Limit。
- Container OOM。
- JVM Ergonomics。

### 16.3 进程发现

验证：

- Host PID。
- Container PID。
- PID Namespace。
- `/proc` 可见性。
- JVM 进程识别。
- 多容器 JVM 隔离。

### 16.4 Attach 兼容性

验证：

- 容器内 Attach。
- 容器外 Attach。
- 同 PID Namespace。
- 不同 PID Namespace。
- 用户权限。
- Mount Namespace。
- 临时目录。
- Socket 文件可见性。

### 16.5 cgroups 兼容性

必须验证 cgroups v1 和 v2 的实际环境差异。

资源指标必须区分：

- Host Capacity。
- Container Limit。
- Container Usage。
- JVM Detected Capacity。

### 16.6 验收标准

容器资源分析不能直接将宿主机资源容量当成 JVM 可用容量。

无法读取 cgroups 时必须明确报告。

---

## 17. JVM 能力探测与兼容性声明

### 17.1 能力探测

产品启动或连接目标 JVM 时，应执行能力探测。

建议定义：

```rust
pub struct JvmCapabilityProfile {
    pub java_version: String,
    pub vendor: Option<String>,
    pub implementation: Option<String>,
    pub architecture: String,

    pub jmx_available: bool,
    pub attach_available: bool,
    pub jfr_available: bool,
    pub jvmti_available: bool,
    pub hprof_available: bool,

    pub virtual_threads_available: bool,
    pub supported_gc: Vec<String>,
    pub limitations: Vec<String>,
}
```

上述结构仅为概念示例，实际模型应区分检测结果、支持状态和检测置信度。

### 17.2 能力状态

建议统一：

| 状态 | 含义 |
|---|---|
| SUPPORTED | 已验证支持 |
| PARTIALLY_SUPPORTED | 部分支持 |
| UNSUPPORTED | 明确不支持 |
| UNAVAILABLE | 当前环境不可用 |
| PERMISSION_DENIED | 权限不足 |
| NOT_DETECTED | 尚未探测 |
| UNKNOWN | 无法判断 |

### 17.3 探测来源

必须记录：

- Version Detection。
- System Property。
- JMX Query。
- Attach Probe。
- JFR Probe。
- Native Capability Probe。
- Environment Inspection。

### 17.4 能力缓存

能力探测结果可以缓存，但必须绑定：

- JVM Instance Identity。
- JVM Start Time。
- Runtime Version。
- Vendor。
- Process Identity。

JVM 重启后应重新探测。

### 17.5 能力声明

Desktop、CLI 和 Agent Skill 必须使用统一能力模型。

不能让不同产品形态对同一个 JVM 得出互相矛盾的支持结论。

---

## 18. 兼容性测试矩阵

### 18.1 核心版本矩阵

建议建立以下基线：

| Java 版本 | OpenJDK / Temurin | Oracle JDK | Corretto | Zulu |
|---|---|---|---|---|
| Java 8 | P0 | P0 | P1 | P1 |
| Java 11 | P0 | P0 | P1 | P1 |
| Java 17 | P0 | P0 | P1 | P1 |
| Java 21 | P0 | P0 | P1 | P1 |
| Java 25 | P0 | P0 | P1 | P1 |

P0 表示首期必须覆盖，P1 表示后续扩展验证。

具体发行版必须选择明确的更新版本和构建号。

### 18.2 功能矩阵

| 能力 | Java 8 | Java 11 | Java 17 | Java 21 | Java 25 |
|---|---|---|---|---|---|
| JVM Discovery | 必测 | 必测 | 必测 | 必测 | 必测 |
| JMX | 必测 | 必测 | 必测 | 必测 | 必测 |
| Attach | 必测 | 必测 | 必测 | 必测 | 必测 |
| JFR | 发行版验证 | 必测 | 必测 | 必测 | 必测 |
| HPROF | 必测 | 必测 | 必测 | 必测 | 必测 |
| GC Log | 必测 | 必测 | 必测 | 必测 | 必测 |
| JVMTI | 必测 | 必测 | 必测 | 必测 | 必测 |
| CPU Profile | 必测 | 必测 | 必测 | 必测 | 必测 |
| Virtual Threads | 不适用 | 不适用 | 不适用 | 必测 | 必测 |
| JVM Internals | 必测 | 必测 | 必测 | 必测 | 必测 |

### 18.3 环境组合

兼容性测试应采用分层组合策略，而不是要求每个发行版、版本、操作系统、架构、GC 和容器配置做完整笛卡尔积。

建议：

1. P0 核心组合全部测试。
2. P1 组合采用代表性覆盖。
3. 高风险 Native Component 组合必须实测。
4. JVM 版本升级时执行差异测试。
5. 历史格式解析执行独立回归测试。

---

## 19. 兼容性测试自动化

### 19.1 自动化架构

```mermaid
flowchart TB
    MATRIX["JVM Test Matrix"]
    PROVISION["Environment Provisioning"]
    JVM["Start Target JVM"]
    DISCOVERY["Discovery Tests"]
    INTERFACE["Interface Tests"]
    COLLECT["Collection Tests"]
    PARSE["Parsing Tests"]
    ANALYZE["Analysis Tests"]
    REPORT["Compatibility Report"]

    MATRIX --> PROVISION
    PROVISION --> JVM
    JVM --> DISCOVERY
    DISCOVERY --> INTERFACE
    INTERFACE --> COLLECT
    COLLECT --> PARSE
    PARSE --> ANALYZE
    ANALYZE --> REPORT
```

### 19.2 JVM 测试环境管理

应建立统一的 JVM Test Environment Manager。

负责：

- 获取指定 JDK。
- 校验 JDK 完整性。
- 配置 JAVA_HOME。
- 启动 JVM。
- 注入测试参数。
- 启动测试 Workload。
- 管理进程。
- 收集日志。
- 清理测试环境。

### 19.3 JVM Workload Generator

必须支持：

- CPU Intensive。
- Memory Intensive。
- GC Intensive。
- Thread Intensive。
- Lock Contention。
- Class Loading。
- JIT Compilation。
- Allocation。
- Async Execution。
- Virtual Thread。
- Trace Generation。

### 19.4 自动化测试报告

每次测试至少生成：

- JVM Version。
- Vendor。
- Build Number。
- OS。
- Architecture。
- GC。
- Feature Set。
- Test Case。
- Result。
- Failure Reason。
- Evidence。
- Compatibility Status。

---

## 20. 兼容性问题分类

### 20.1 问题类型

| 类型 | 说明 |
|---|---|
| VERSION_INCOMPATIBLE | JVM 版本不兼容 |
| VENDOR_DIFFERENCE | 发行版差异 |
| FEATURE_UNAVAILABLE | 功能不可用 |
| API_INCOMPATIBLE | API 不兼容 |
| FORMAT_INCOMPATIBLE | 文件格式不兼容 |
| ABI_INCOMPATIBLE | ABI 不兼容 |
| PERMISSION_RESTRICTED | 权限受限 |
| ENVIRONMENT_RESTRICTED | 环境限制 |
| PARTIAL_DATA | 数据不完整 |
| PERFORMANCE_DEGRADATION | 性能退化 |

### 20.2 兼容性严重程度

| 等级 | 说明 |
|---|---|
| C0 | 核心功能无法运行 |
| C1 | 主要诊断能力不可用 |
| C2 | 部分分析能力受限 |
| C3 | 非关键能力降级 |
| C4 | 不影响功能的已知差异 |

### 20.3 兼容性结论

每个环境应得到明确结论：

- FULLY_SUPPORTED。
- SUPPORTED_WITH_LIMITATIONS。
- PARTIALLY_SUPPORTED。
- UNSUPPORTED。
- NOT_VERIFIED。

NOT_VERIFIED 不等于 UNSUPPORTED。

---

## 21. 兼容性回归测试

### 21.1 回归触发条件

以下变化必须触发兼容性回归：

- Rust 工具链升级。
- 关键依赖升级。
- JVM Parser 修改。
- JFR Event Schema 修改。
- HPROF Parser 修改。
- Native Component 修改。
- Attach 实现修改。
- Profiler 修改。
- JVM Capability Model 修改。
- 新 Java 版本支持。
- 新 JDK 发行版支持。

### 21.2 回归范围

至少覆盖：

1. JVM 发现。
2. JMX。
3. Attach。
4. JFR。
5. HPROF。
6. GC Log。
7. Thread Dump。
8. CPU Profile。
9. JVMTI。
10. 容器资源识别。

### 21.3 历史文件回归

每次 Parser 修改必须使用历史 Golden Dataset 验证。

新增版本支持不得破坏既有格式的解析结果。

---

## 22. 兼容性验收标准

### 22.1 P0 环境

P0 环境必须：

- JVM 发现通过。
- 核心监控能力通过。
- 支持范围内的采集能力通过。
- 核心文件解析通过。
- 核心分析能力通过。
- 错误和降级状态正确。
- 资源和安全约束通过。

### 22.2 P1 环境

P1 环境必须：

- 基础运行能力通过。
- 关键采集路径通过。
- 主要解析路径通过。
- 已知限制明确。
- 不发生数据破坏。
- 不发生未授权操作。

### 22.3 新版本准入

新增 Java 版本必须完成：

1. JVM Discovery。
2. JMX。
3. Attach。
4. JFR。
5. GC Log。
6. HPROF。
7. Thread Dump。
8. CPU Profiling。
9. JVM 内部事件。
10. 兼容性报告。

不要求新版本的每项 JVM 内部事件都必须受支持，但必须准确声明支持边界。

### 22.4 发布门禁

任何 P0 环境出现 C0 或 C1 级缺陷时，不得将该环境声明为完整支持。

---

## 23. 兼容性验证交付物

| 编号 | 交付物 | 内容 |
|---|---|---|
| JC-001 | JVM Compatibility Matrix | JVM 环境矩阵 |
| JC-002 | JDK Environment Manifest | JDK 版本和构建信息 |
| JC-003 | JVM Workload Suite | 标准工作负载 |
| JC-004 | Compatibility Test Cases | 兼容性测试用例 |
| JC-005 | Golden Runtime Dataset | 标准运行时数据 |
| JC-006 | Compatibility Execution Report | 执行报告 |
| JC-007 | Capability Profile | JVM 能力画像 |
| JC-008 | Compatibility Defect List | 兼容性缺陷清单 |
| JC-009 | Compatibility Limitations | 已知限制 |
| JC-010 | Release Compatibility Statement | 正式兼容性声明 |

---

## 24. 与其他规范的关系

| 规范 | 关系 |
|---|---|
| JPA-01-001 业务能力架构规范 | 定义兼容性覆盖的业务能力 |
| JPA-02 领域本体与数据模型 | 定义 JVM 和事件语义 |
| JPA-03-002 JMX 采集规范 | JMX 兼容性测试依据 |
| JPA-03-003 JFR 采集规范 | JFR 兼容性测试依据 |
| JPA-03-004 Attach 与动态诊断规范 | Attach 兼容性测试依据 |
| JPA-03-005 JVMTI Agent 规范 | JVMTI 兼容性测试依据 |
| JPA-03-006 CPU Profiler 集成规范 | Profiler 兼容性测试依据 |
| JPA-03-007 HPROF 采集与接入规范 | HPROF 兼容性测试依据 |
| JPA-03-008 GC Log 采集规范 | GC Log 兼容性测试依据 |
| JPA-04 分析引擎 | 分析结果兼容性验证依据 |
| JPA-05 运行时诊断与安全 | 诊断操作兼容性验证依据 |
| JPA-07-007 跨平台兼容规范 | 操作系统和架构验证依据 |
| JPA-07-009 测试与质量保障规范 | 测试质量管理依据 |
| JPA-08-001 功能验证规范 | 功能测试用例基础 |

---

## 25. 后续实施事项

建议按以下顺序实施：

1. 建立 JDK 发行版和版本矩阵。
2. 建立 JDK 自动下载与校验机制。
3. 建立 JVM Test Environment Manager。
4. 建立 JVM Workload Generator。
5. 建立 JMX 自动化测试。
6. 建立 Attach 自动化测试。
7. 建立 JFR 历史文件测试集。
8. 建立 HPROF Golden Dataset。
9. 建立 GC Log 历史格式测试集。
10. 建立 Thread Dump 版本测试集。
11. 建立 JVMTI 测试 Agent。
12. 建立 CPU Profiler 兼容性测试。
13. 建立 Java 21/25 虚拟线程测试集。
14. 建立容器兼容性测试环境。
15. 建立 JVM Capability Profile。
16. 建立兼容性自动化报告。
17. 将 P0 兼容性矩阵纳入 CI/CD。

---

**文档结束**