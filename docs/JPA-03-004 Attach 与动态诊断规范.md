# JPA-03-004 Attach 与动态诊断规范

- **规范编号**：JPA-03-004
- **规范名称**：Attach 与动态诊断规范
- **英文名称**：JVM Attach and Dynamic Diagnostics Specification
- **版本**：V1.0
- **状态**：初稿
- **所属系列**：JPA-03 采集与集成架构
- **适用产品**：Java Performance Intelligence Platform
- **技术基线**：Rust + Java Attach Bridge
- **关联规范**：
  - JPA-02-001《JVM 性能分析领域本体规范》
  - JPA-02-002《JVM 实例与运行环境本体规范》
  - JPA-02-010《性能诊断与证据本体规范》
  - JPA-03-001《JVM 数据采集总体规范》
  - JPA-03-002《JMX 采集规范》
  - JPA-03-003《JFR 采集规范》
  - JPA-03-005《JVMTI Agent 规范》
  - JPA-05-001《在线诊断规范》
  - JPA-05-006《诊断任务编排规范》
  - JPA-05-007《生产环境安全控制规范》
  - JPA-05-008《诊断操作审计规范》
  - JPA-07-001《Rust 总体技术架构规范》

---

## 1. 概述

### 1.1 建设目的

建立统一的 JVM Attach 与动态诊断接入能力，使平台能够在不要求用户预先配置完整诊断环境的情况下，对已运行 JVM 执行受控的运行时诊断操作。

核心目标：

1. 发现本机运行中的 JVM 进程。
2. 建立目标 JVM 身份。
3. 检查 Attach 能力和环境限制。
4. 通过标准 Attach API 建立诊断连接。
5. 动态加载经过授权的 Java Agent。
6. 执行受控诊断命令。
7. 支持 JFR 动态录制管理。
8. 支持诊断 Agent 生命周期管理。
9. 采集目标 JVM 的诊断结果。
10. 对所有可能影响目标 JVM 的操作实施权限控制和审计。

### 1.2 产品定位

Attach 是平台连接正在运行的 JVM 的重要技术入口。

它不是一个独立的性能分析引擎，而是一个运行时接入和诊断执行机制。

```mermaid
flowchart TB
    A[Performance Platform]
    B[Process Discovery]
    C[Target JVM Verification]
    D[Attach Adapter]
    E[Java Attach API]
    F[Target JVM]
    G[Agent Loading]
    H[Diagnostic Execution]
    I[Data Collection]

    A --> B
    B --> C
    C --> D
    D --> E
    E --> F
    F --> G
    G --> H
    H --> I
```

### 1.3 设计原则

| 原则 | 说明 |
|---|---|
| 标准 API 优先 | 优先使用受支持的 Java Attach API |
| 只读优先 | 默认选择不改变目标 JVM 行为的诊断操作 |
| 显式授权 | 动态加载 Agent 和高开销诊断必须获得授权 |
| 身份验证 | PID 不作为 JVM 永久身份 |
| 生命周期隔离 | Attach 连接、Agent 和 JVM 实例分别管理 |
| 最小权限 | 不以管理员权限作为默认运行方式 |
| 资源预算 | 所有诊断任务设置资源上限 |
| 可审计 | 记录目标、操作者、命令、参数、结果和时间 |
| 可恢复 | 对连接失败、Agent 异常和目标退出提供受控恢复机制 |

### 1.4 非目标

本规范不负责：

- 实现完整 JVM Attach 协议。
- 实现完整 JVMTI 功能。
- 定义所有 Java Agent 内部逻辑。
- 提供任意 Java 代码执行能力。
- 提供任意 Shell 命令执行能力。
- 直接负责性能根因推断。
- 自动修改目标 JVM 配置。
- 保证所有 JVM 都支持 Attach。

---

## 2. 技术基础与能力边界

### 2.1 Attach API

Java Attach API 允许管理工具连接到本机正在运行的 JVM，并执行部分运行时管理操作。

主要接口：

```text
com.sun.tools.attach.VirtualMachine
com.sun.tools.attach.VirtualMachineDescriptor
com.sun.tools.attach.AttachNotSupportedException
com.sun.tools.attach.AgentLoadException
com.sun.tools.attach.AgentInitializationException
```

主要操作：

- List JVM。
- Attach JVM。
- Load Agent。
- Load Agent Library。
- Get System Properties。
- Get Agent Properties。
- Detach。

具体能力受 JDK 发行版、版本、操作系统、目标 JVM 配置和权限影响。

### 2.2 Attach 与 JMX 的区别

| 对比项 | Attach | JMX |
|---|---|---|
| 核心职责 | 连接目标 JVM 并执行管理操作 | 读取和管理 MBean |
| 典型使用 | 动态加载 Agent | 持续采集 JVM 指标 |
| 连接范围 | 通常是本机目标 JVM | 本地或远程 JVM |
| 动态能力 | 可加载 Agent | 依赖已有 MBean 能力 |
| 远程支持 | 非标准远程管理机制 | 支持远程 Connector |
| 风险 | 可能改变 JVM 行为 | 主要取决于访问的 MBean 操作 |
| 生命周期 | 短时连接或操作会话 | 可长期维护连接 |

Attach 不应替代 JMX。

### 2.3 Attach 与 JVMTI 的区别

Attach 是接入机制。

JVMTI 是 JVM Tool Interface，提供更底层的 JVM 运行时能力。

典型关系：

```text
Attach API
    ↓
Load Java Agent / Native Agent
    ↓
Agent Initialization
    ↓
JVMTI or Instrumentation API
    ↓
Runtime Observation
```

Attach 本身不提供完整方法级、线程级和对象级分析能力。

### 2.4 能力限制

以下情况可能导致 Attach 不可用：

- JVM 禁止 Attach。
- JVM 已退出。
- 用户权限不足。
- 目标进程不属于当前用户。
- 容器 PID Namespace 隔离。
- 不同用户或命名空间限制。
- 目标 JVM 不支持相应 Attach 实现。
- 目标 JVM 处于异常状态。
- JDK 工具组件缺失。
- 操作系统安全策略限制。
- Linux 临时目录或文件系统权限问题。

采集器必须将不可用原因分类记录。

---

## 3. JVM 进程发现

### 3.1 发现目标

平台应支持发现：

- 当前用户的 JVM 进程。
- 用户有权限访问的 JVM 进程。
- 指定 PID 对应的 JVM。
- 指定运行环境中的 JVM。
- 已登记的 JVM 实例。

### 3.2 发现方式

建议采用多层发现机制：

| 发现方式 | 用途 |
|---|---|
| Java Attach API List | 标准 JVM 发现 |
| 操作系统进程枚举 | 进程级候选发现 |
| JVM 命令行识别 | 辅助 JVM 识别 |
| /proc 信息 | Linux 进程补充信息 |
| JMX 发现 | 已开放管理接口的 JVM |
| 用户指定 PID | 精确目标选择 |
| 容器运行时信息 | 容器进程映射 |

不同发现方式产生的身份信息可信度不同。

### 3.3 JVM 候选识别

发现进程后，平台应执行候选识别：

```text
Process
├── PID
├── Process Start Time
├── Executable
├── Command Line
├── User
├── Working Directory
├── Environment
├── Container Identity
└── JVM Candidate
```

不能仅根据进程名称包含 `java` 就认定为 JVM。

### 3.4 JVM 身份

JVM 实例身份必须遵循 JPA-02-002。

至少考虑：

- PID。
- Process Start Time。
- JVM Start Time。
- JVM Runtime Name。
- JVM Vendor。
- JVM Version。
- Host Identity。
- Container Identity。
- Runtime Environment。

PID 可能被复用。

目标 JVM 退出后再次启动，即使 PID 相同，也必须创建新的 JVMInstance。

### 3.5 目标确认

执行 Attach 前必须验证：

1. 目标进程仍然存在。
2. 目标进程身份未变化。
3. 目标进程具备 JVM 特征。
4. 目标 JVM 与用户选择的目标一致。
5. 当前用户具备访问权限。
6. 目标 JVM 支持所需操作。

如果身份无法可靠确认，应要求用户重新选择目标，而不是自动执行。

---

## 4. Attach 连接模型

### 4.1 连接流程

```mermaid
sequenceDiagram
    participant P as Platform
    participant B as Attach Bridge
    participant O as OS
    participant J as Target JVM

    P->>B: Attach Request
    B->>O: Verify Process
    O-->>B: Process Identity
    B->>J: Attach
    J-->>B: Attach Session
    B->>J: Execute Approved Operation
    J-->>B: Operation Result
    B->>J: Detach
    B-->>P: Result + Audit
```

### 4.2 Attach 会话

定义统一 AttachSession：

| 属性 | 说明 |
|---|---|
| Session ID | Attach 会话标识 |
| JVM Instance ID | 目标 JVM |
| Process ID | 目标 PID |
| Bridge ID | 执行 Attach 的 Bridge |
| Started At | 会话开始时间 |
| Ended At | 会话结束时间 |
| Operation | 执行操作 |
| State | 会话状态 |
| Result | 执行结果 |
| Error | 错误信息 |

### 4.3 会话状态

```text
CREATED
  ↓
VALIDATING
  ↓
ATTACHING
  ↓
ATTACHED
  ↓
EXECUTING
  ↓
DETACHING
  ↓
COMPLETED
```

异常状态：

- REJECTED。
- FAILED。
- TIMEOUT。
- TARGET_EXITED。
- CANCELLED。
- DETACH_FAILED。

### 4.4 会话约束

- 单个 AttachSession 只能绑定一个 JVMInstance。
- 不允许在会话中静默切换目标 PID。
- Attach 完成后应尽快 Detach。
- 每次操作必须记录开始和结束时间。
- 超时操作应进入受控终止流程。
- Detach 失败必须记录，不能伪装成成功。

### 4.5 并发控制

同一 JVM 可以存在多个管理连接，但不应无限并发执行 Attach 操作。

建议：

- 默认限制同一 JVM 的并发 Attach 操作。
- 对相同操作进行去重或串行化。
- 对 Agent 加载和动态诊断操作执行互斥控制。
- 避免多个任务同时修改同一 Recording 配置。
- 对目标 JVM 维护诊断操作锁。

操作锁属于平台协调机制，不应误认为 JVM 自身具有完全相同的互斥保证。

---

## 5. Attach Bridge 架构

### 5.1 架构决策

平台采用 Rust Core + Java Attach Bridge。

原因：

1. Attach API 属于 Java 生态。
2. JDK 发行版和平台实现差异较多。
3. Java 标准接口具有更好的兼容性。
4. 避免 Rust 直接实现复杂的 Attach 内部协议。
5. 便于复用标准 Java Agent 加载机制。

### 5.2 架构

```mermaid
flowchart TB
    A[Desktop / CLI / Agent Skill]
    B[Rust Diagnostic Core]
    C[Process Discovery]
    D[Attach Adapter]
    E[Java Attach Bridge]
    F[Java Attach API]
    G[Target JVM]
    H[Agent Loader]
    I[Diagnostic Agent]
    J[Data Transport]

    A --> B
    B --> C
    B --> D
    D --> E
    E --> F
    F --> G
    G --> H
    H --> I
    I --> J
    J --> B
```

### 5.3 Java Bridge 职责

- JVM 进程发现。
- Attach API 调用。
- 目标身份校验。
- Agent 加载。
- 系统属性读取。
- Agent 属性读取。
- Detach。
- Attach 异常处理。
- 结果序列化。

### 5.4 Rust Core 职责

- 诊断任务管理。
- 权限和授权。
- 操作策略。
- 目标 JVM 身份管理。
- Attach 任务调度。
- 资源预算。
- Bridge 生命周期管理。
- 数据接收。
- 审计。
- 诊断结果管理。

### 5.5 Bridge 协议

建议使用版本化 JSON Lines 或 Protobuf。

请求示例：

```json
{
  "protocol_version": "1.0",
  "request_id": "attach-001",
  "operation": "attach",
  "target": {
    "pid": 12345,
    "jvm_instance_id": "jvm-instance-001"
  },
  "options": {
    "timeout_ms": 10000
  }
}
```

响应必须包含：

- Request ID。
- Target Identity。
- Operation。
- Success。
- Result。
- Error Code。
- Error Message。
- Duration。
- Protocol Version。

PID 必须经过二次身份验证，不能直接信任请求中的 PID。

---

## 6. Java Agent 动态加载

### 6.1 Agent 类型

平台支持的 Agent 分为：

| 类型 | 说明 |
|---|---|
| Java Instrumentation Agent | 使用 Instrumentation API |
| JVMTI Agent | 通过 Native Agent 访问 JVMTI |
| Diagnostic Agent | 平台自有诊断 Agent |
| Third-party Agent | 经批准的第三方 Agent |

不同类型 Agent 的加载接口和权限要求不同。

### 6.2 Java Agent

Java Agent 通常通过 JAR Manifest 声明：

```text
Premain-Class
Agent-Class
Can-Redefine-Classes
Can-Retransform-Classes
```

运行时动态加载使用 Agent-Class 对应的入口机制。

Agent 应提供：

```java
public static void agentmain(
    String agentArgs,
    Instrumentation instrumentation
)
```

具体签名和加载方式应遵循 Java Instrumentation API。

### 6.3 Agent 加载流程

```mermaid
flowchart TD
    A[Agent Load Request]
    B[Authorization]
    C[Agent Artifact Verification]
    D[Target JVM Validation]
    E[Resource Budget Check]
    F[Attach]
    G[Load Agent]
    H[Agent Initialization]
    I[Health Check]
    J[Active]

    A --> B
    B --> C
    C --> D
    D --> E
    E --> F
    F --> G
    G --> H
    H --> I
    I --> J
```

### 6.4 Agent Artifact 验证

Agent 加载前必须验证：

- Agent 文件存在。
- 文件格式正确。
- Manifest 完整。
- 版本兼容。
- SHA-256 等文件完整性校验。
- 签名或可信来源。
- 权限范围。
- 资源预算。
- 允许的操作类型。

不允许加载未经验证的任意 JAR。

### 6.5 Agent 初始化

Agent 必须提供初始化状态：

- INITIALIZING。
- INITIALIZED。
- DEGRADED。
- FAILED。
- STOPPING。
- STOPPED。

初始化失败时必须返回可解释错误。

不能因为 Agent JAR 成功加载就认为 Agent 已经正常运行。

### 6.6 Agent 参数

Agent 参数必须采用结构化配置。

不得简单地将任意用户输入拼接为命令或执行代码。

参数至少包括：

- Agent Version。
- Configuration Version。
- Enabled Capabilities。
- Collection Budget。
- Session ID。
- Data Transport Configuration。

### 6.7 Agent 幂等性

Agent 应支持：

- 重复加载检测。
- 相同版本识别。
- 不兼容版本拒绝。
- 重复任务防护。
- 配置版本检查。

同一个 JVM 中不得无控制地重复加载多个相同诊断 Agent 实例。

---

## 7. Agent 生命周期管理

### 7.1 生命周期

```text
NOT_LOADED
    ↓
LOADING
    ↓
INITIALIZING
    ↓
ACTIVE
    ↓
STOPPING
    ↓
STOPPED
```

异常状态：

- LOAD_FAILED。
- INIT_FAILED。
- DEGRADED。
- CRASHED。
- UNKNOWN。

### 7.2 停止机制

动态加载的 Java Agent 不一定能够通过 Attach API 对应的标准接口直接卸载。

因此必须明确区分：

1. 停止 Agent 采集任务。
2. 停止 Agent 内部线程。
3. 关闭 Agent 数据通道。
4. 清理 Agent 资源。
5. 恢复可恢复的 Instrumentation 变更。
6. 完全从 JVM 中卸载 Agent。

前五项可通过 Agent 自身设计实现。

第六项不能作为通用保证。

### 7.3 Agent 资源管理

Agent 必须：

- 限制后台线程数量。
- 限制内存缓冲区。
- 限制数据传输速率。
- 支持任务取消。
- 支持优雅停止。
- 防止线程泄漏。
- 防止 ClassLoader 泄漏。
- 防止异常影响目标 JVM。

### 7.4 Agent 崩溃

Agent 异常退出时：

- 不应自动重载而不经授权。
- 应停止相关采集任务。
- 保留已产生的数据。
- 记录异常和 JVM 状态。
- 评估是否存在残留线程和资源。
- 向用户报告不完整结果。

---

## 8. 动态诊断操作

### 8.1 操作分类

| 分类 | 操作 | 风险 |
|---|---|---|
| 进程信息 | JVM 身份读取 | O0-O1 |
| 运行状态 | JVM 状态查询 | O1 |
| JFR 管理 | Recording 控制 | O1-O3 |
| 线程快照 | Thread Dump | O1-O2 |
| CPU 采样 | Profiler 启动 | O2-O4 |
| 对象分配 | Allocation Profiling | O2-O4 |
| 方法追踪 | 动态方法追踪 | O3-O4 |
| Heap Dump | 导出堆快照 | O4 |
| 参数变更 | JVM 运行配置修改 | O3-O4 |
| 字节码增强 | 动态 Instrumentation | O4 |

风险等级应通过实测和目标 JVM 环境进一步校准。

### 8.2 只读诊断

默认允许经过授权的低开销查询：

- JVM 版本。
- JVM 运行时间。
- JVM 启动参数（脱敏）。
- 运行环境。
- JFR Recording 状态。
- 线程数量。
- 基础内存状态。

### 8.3 主动诊断

主动诊断可能改变目标 JVM 的资源使用或执行行为。

例如：

- 动态加载 Agent。
- CPU Profiler。
- 方法级追踪。
- Heap Dump。
- 动态 Instrumentation。

必须进行显式授权。

### 8.4 操作白名单

所有操作都必须进入统一 Operation Registry。

每项操作声明：

```text
DiagnosticOperation
├── Operation ID
├── Name
├── Category
├── Required Capability
├── Required Permission
├── Risk Level
├── Resource Budget
├── Timeout Policy
├── Reversibility
├── Audit Policy
└── Compatibility
```

未知操作默认拒绝。

### 8.5 命令执行限制

平台不得提供默认开放的：

- 任意 Shell 命令执行。
- 任意 Java 代码执行。
- 任意 DiagnosticCommand。
- 任意 MBean Operation。
- 任意 Agent 加载。
- 任意 JVM 参数修改。

如未来需要支持特定操作，必须通过明确的插件或操作契约注册，并纳入权限与审计体系。

---

## 9. Attach 与 JFR 协同

### 9.1 功能关系

Attach 可作为动态管理 JFR 的一种接入方式。

典型能力：

- 创建 Recording。
- 修改 Recording 配置。
- 启动 Recording。
- 停止 Recording。
- 导出 Recording。
- 查询 Recording 状态。

但具体实现应优先采用 JFR 官方管理 API 或受支持的管理接口。

### 9.2 任务编排

```mermaid
sequenceDiagram
    participant U as User
    participant P as Platform
    participant A as Attach Bridge
    participant J as Target JVM
    participant R as JFR Recorder

    U->>P: Start JFR Diagnostic
    P->>P: Validate Authorization
    P->>A: Attach Request
    A->>J: Attach
    A->>R: Start Recording
    R-->>A: Recording ID
    A-->>P: Recording Started
    P-->>U: Status
    U->>P: Stop Recording
    P->>A: Stop Request
    A->>R: Stop and Dump
    R-->>A: JFR File
    A-->>P: Recording Artifact
```

### 9.3 数据归属

JFR 文件归属于：

- JVMInstance。
- Recording。
- DiagnosticSession。
- CollectionTask。

文件必须能够追溯到触发它的诊断操作。

---

## 10. 操作系统与容器兼容

### 10.1 Linux

需要考虑：

- UID / GID。
- `/proc` 权限。
- PID Namespace。
- Mount Namespace。
- User Namespace。
- `/tmp` 权限。
- Attach 临时文件。
- SELinux。
- AppArmor。
- 容器安全策略。

Attach 依赖的临时文件和进程访问机制可能受到文件系统与命名空间限制。

### 10.2 macOS

需要考虑：

- 进程所有权。
- 系统安全机制。
- JDK 发行版差异。
- Attach 权限。
- 临时目录权限。
- 目标 JVM 的可发现性。

### 10.3 Windows

需要考虑：

- 进程访问权限。
- 用户账户。
- 管理员权限。
- JDK 工具组件。
- 临时目录权限。
- 进程架构兼容。

### 10.4 容器环境

容器环境必须区分：

- 宿主机 PID。
- 容器 PID。
- PID Namespace。
- 容器用户。
- 容器文件系统。
- 容器运行时。

平台不得假设宿主机发现的 PID 可直接用于容器内 Attach。

需要明确 Attach Bridge 所处的命名空间以及目标 JVM 的可访问路径。

### 10.5 容器接入策略

建议支持：

1. 容器内部 Bridge。
2. 与目标 JVM 同用户运行的 Sidecar。
3. 受控宿主机诊断进程。
4. 用户显式指定的容器诊断入口。

不得通过无约束的特权容器规避权限控制。

---

## 11. 兼容性与版本策略

### 11.1 JDK 兼容范围

| Java 版本 | 策略 |
|---|---|
| Java 8 | 根据具体 JDK 发行版验证 Attach API |
| Java 11 | 标准 Attach API 能力检测 |
| Java 17 | 标准 Attach API 能力检测 |
| Java 21 | 标准 Attach API，兼顾虚拟线程环境 |
| Java 25 | 按对应版本执行兼容性检测 |

不能将 Java 版本字符串作为唯一兼容性判断依据。

### 11.2 Attach 组件检查

需要检测：

- Attach API 是否存在。
- 当前运行环境是否允许 Attach。
- 目标 JVM 是否支持 Attach。
- 工具 JDK 是否兼容目标 JVM。
- 进程架构是否匹配。
- 操作系统支持情况。
- 目标进程权限。

### 11.3 JVM 参数限制

某些 JVM 参数会限制 Attach 或动态 Agent 加载。

平台应识别相关配置，并给出明确说明。

特别是动态 Agent 加载策略在不同 JDK 版本中可能发生变化。

必须将以下状态分开：

- Attach 不支持。
- Attach 被禁用。
- 动态 Agent 加载被禁止。
- Agent 加载失败。
- Agent 初始化失败。

这些状态不能统一报告为 Attach Failed。

---

## 12. 安全与授权

### 12.1 安全分级

| 等级 | 操作 | 授权策略 |
|---|---|---|
| S0 | JVM 基础信息读取 | 基础访问权限 |
| S1 | 常规运行状态查询 | 诊断权限 |
| S2 | 常规 JFR / Thread 诊断 | 诊断任务授权 |
| S3 | CPU / Allocation Profiling | 显式授权 |
| S4 | Heap Dump / 动态插桩 | 强授权与风险确认 |

### 12.2 授权对象

授权必须绑定：

- 操作人。
- 目标 JVMInstance。
- 操作类型。
- 参数范围。
- 资源预算。
- 时间范围。
- 结果存储策略。

不能只对某个 PID 授权，而忽略 PID 复用和 JVM 重启。

### 12.3 双重确认

对于高风险操作，可要求：

1. 用户选择目标 JVM。
2. 平台展示目标身份。
3. 展示预计操作影响。
4. 展示资源预算。
5. 用户确认。
6. 执行前再次验证目标身份。

### 12.4 凭据与敏感信息

禁止：

- 明文日志输出凭据。
- 将敏感参数写入命令行。
- 未经脱敏保存 JVM 参数。
- 将 Agent 参数中的秘密写入普通日志。
- 在诊断报告中泄露敏感路径和配置。

### 12.5 操作审计

审计记录至少包含：

- Audit ID。
- User ID。
- Diagnostic Session ID。
- JVM Instance ID。
- Process Identity。
- Operation ID。
- Operation Parameters（脱敏）。
- Authorization Record。
- Start Time。
- End Time。
- Result。
- Error。
- Resource Usage。
- Agent Version。

---

## 13. 资源预算与生产环境保护

### 13.1 资源预算

每个操作必须定义：

- Maximum Duration。
- CPU Budget。
- Memory Budget。
- Disk Budget。
- Maximum Output Size。
- Maximum Concurrent Tasks。
- Maximum Event Rate。

### 13.2 自适应保护

当发现目标 JVM 已处于高负载状态时，可根据策略：

- 延迟高开销诊断。
- 降低采样频率。
- 缩短采集时长。
- 限制输出数据。
- 暂停非必要操作。
- 请求用户重新确认。

不能将高负载状态作为自动执行更强诊断操作的理由。

### 13.3 诊断开销记录

每次诊断任务应记录：

- 操作前目标 JVM 指标。
- 操作期间目标 JVM 指标。
- 操作后目标 JVM 指标。
- Agent 自身资源消耗。
- 数据传输开销。
- 诊断工具资源消耗。

诊断工具开销与目标应用本身资源消耗应尽可能分离。

---

## 14. Rust 技术实现建议

### 14.1 核心模块

建议模块：

```text
jpa-attach
├── process-discovery
├── process-identity
├── attach-adapter
├── attach-session
├── bridge-manager
├── agent-manager
├── operation-registry
├── authorization
├── resource-budget
├── diagnostic-executor
├── audit
└── result-transport
```

### 14.2 核心 Trait

```rust
pub trait ProcessDiscovery {
    fn discover(
        &self,
    ) -> Result<Vec<JvmProcessCandidate>, DiscoveryError>;
}

pub trait AttachProvider {
    fn capabilities(
        &self,
    ) -> Result<AttachCapabilities, AttachError>;

    fn attach(
        &self,
        target: &JvmTarget,
    ) -> Result<AttachSession, AttachError>;
}

pub trait AgentManager {
    fn load_agent(
        &self,
        session: &AttachSession,
        artifact: &AgentArtifact,
        config: &AgentConfig,
    ) -> Result<AgentInstance, AgentError>;

    fn query_agent(
        &self,
        instance: &AgentInstance,
    ) -> Result<AgentStatus, AgentError>;
}
```

以上为接口设计示例，最终类型应与统一领域模型对齐。

### 14.3 操作契约

所有操作统一经过：

```text
DiagnosticOperationExecutor
```

执行流程：

```text
Request
  ↓
Target Verification
  ↓
Authorization
  ↓
Capability Validation
  ↓
Resource Budget Validation
  ↓
Operation Execution
  ↓
Result Validation
  ↓
Audit
  ↓
Evidence Storage
```

禁止 Desktop、CLI 和 Agent Skill 各自实现绕过统一授权的 Attach 操作。

### 14.4 错误模型

统一错误类别：

- PROCESS_NOT_FOUND。
- JVM_NOT_IDENTIFIED。
- TARGET_IDENTITY_CHANGED。
- ATTACH_NOT_SUPPORTED。
- ATTACH_DISABLED。
- PERMISSION_DENIED。
- TOOLCHAIN_INCOMPATIBLE。
- AGENT_ARTIFACT_INVALID。
- AGENT_LOAD_FAILED。
- AGENT_INIT_FAILED。
- OPERATION_NOT_AUTHORIZED。
- RESOURCE_BUDGET_EXCEEDED。
- TARGET_EXITED。
- ATTACH_TIMEOUT。
- DETACH_FAILED。
- BRIDGE_FAILED。

错误必须保留底层原因和可操作的处理建议。

---

## 15. 数据模型与 SQLite 存储

### 15.1 核心实体

```text
JvmProcessCandidate
JvmProcessIdentity
AttachSession
AttachOperation
AttachCapability
AgentArtifact
AgentInstance
AgentLifecycleRecord
DiagnosticOperation
DiagnosticAuthorization
DiagnosticExecution
DiagnosticAudit
DiagnosticResourceUsage
DiagnosticArtifact
```

### 15.2 建议数据表

| 表名 | 用途 |
|---|---|
| jvm_process_candidates | JVM 候选进程 |
| jvm_process_identities | 进程身份 |
| attach_sessions | Attach 会话 |
| attach_operations | Attach 操作 |
| attach_capabilities | Attach 能力检测 |
| agent_artifacts | Agent 制品 |
| agent_instances | Agent 实例 |
| agent_lifecycle_records | Agent 生命周期 |
| diagnostic_operations | 诊断操作定义 |
| diagnostic_authorizations | 操作授权 |
| diagnostic_executions | 执行记录 |
| diagnostic_audits | 审计记录 |
| diagnostic_resource_usage | 资源消耗 |

### 15.3 身份一致性

所有 AttachSession 必须引用 JVMInstance ID。

执行前必须再次校验：

```text
Requested JVMInstance
    ==
Current Process Identity
```

如果不一致，操作必须终止。

---

## 16. 测试与验收

### 16.1 进程发现测试

- 本地 JVM 发现。
- 非 JVM 进程排除。
- 多 JVM 进程。
- PID 复用。
- JVM 重启。
- 不同用户进程。
- 容器 PID 映射。

### 16.2 Attach 测试

- 正常 Attach。
- Attach 权限拒绝。
- Attach 禁用。
- 目标 JVM 退出。
- 工具 JDK 不兼容。
- Attach 超时。
- Detach 失败。
- 并发 Attach。

### 16.3 Agent 测试

- Agent 加载。
- Agent 初始化。
- Agent 重复加载。
- Agent 版本冲突。
- Agent 参数错误。
- Agent 运行时异常。
- Agent 停止。
- Agent 资源清理。
- Agent 无法完全卸载。

### 16.4 安全测试

- 未授权 Attach。
- 未授权 Agent 加载。
- 未授权高风险诊断。
- 非法 Agent 文件。
- Agent 文件篡改。
- 凭据泄露。
- 审计记录缺失。
- 目标身份变化。

### 16.5 兼容性测试

覆盖：

- Java 8。
- Java 11。
- Java 17。
- Java 21。
- Java 25。
- Linux。
- macOS。
- Windows。
- Docker。
- Kubernetes 典型容器环境。

### 16.6 验收标准

1. 支持本机 JVM 进程发现。
2. 支持可靠 JVM 身份识别。
3. 支持标准 Attach API。
4. 支持 Attach 能力检测。
5. 支持 Java Agent 动态加载。
6. 支持 Agent 生命周期管理。
7. 支持诊断操作白名单。
8. 支持授权和审计。
9. 支持资源预算。
10. 支持 Linux、macOS、Windows 的兼容性检测。
11. 支持容器环境限制识别。
12. 支持 JVM 重启和 PID 复用检测。
13. 不允许未经授权执行高风险操作。
14. 不承诺所有动态 Agent 都能完全卸载。
15. 不将 Attach 能力等同于 JVMTI 能力。

---

## 17. 与其他规范的关系

| 规范 | 关系 |
|---|---|
| JPA-03-001 | 统一采集任务和执行模型 |
| JPA-03-002 | JMX 数据采集 |
| JPA-03-003 | JFR Recording 动态管理 |
| JPA-03-005 | JVMTI Agent 技术实现 |
| JPA-03-006 | CPU Profiler 的动态接入 |
| JPA-03-010 | 运行时探针和字节码增强 |
| JPA-05-001 | 在线诊断流程 |
| JPA-05-006 | 诊断任务编排 |
| JPA-05-007 | 生产环境安全控制 |
| JPA-05-008 | 诊断操作审计 |
| JPA-07-001 | Rust 核心技术架构 |

Attach 是诊断接入机制，不能取代业务诊断、采集器和分析引擎。

---

## 18. 版本演进

### V1.0

- JVM 进程发现。
- Attach API。
- JVM 身份校验。
- Java Agent 动态加载。
- Agent 生命周期管理。
- 基础诊断操作。
- 权限和审计。
- Rust + Java Bridge。

### V1.1

- 容器环境增强。
- Agent 多版本管理。
- 动态诊断任务恢复。
- Agent 健康检查增强。
- 资源预算自适应。

### V1.2

- 多 JVM 批量诊断。
- 远程诊断代理。
- Agent 能力协商。
- 诊断操作策略中心。

### V2.0

- 分布式 JVM 诊断编排。
- 智能诊断触发。
- 多实例协同分析。
- 更完整的诊断 Agent 管理体系。

---

## 19. 规范总结

本规范确定以下架构决策：

1. Attach 是 JVM 动态诊断接入机制，不是性能分析引擎。
2. 使用 Rust Core + Java Attach Bridge。
3. PID 不作为 JVM 永久身份。
4. Attach 前必须验证目标身份和操作权限。
5. Java Agent 必须经过制品校验和授权。
6. Agent 生命周期必须独立管理。
7. 动态加载不等于可以完全卸载。
8. 高开销操作必须具有资源预算。
9. 生产环境诊断默认只读、低开销。
10. 所有操作必须进入统一审计体系。
11. 容器环境必须处理 PID Namespace 和用户权限。
12. Desktop、CLI、Agent Skill 共享统一诊断执行核心。

**本规范为平台建立了安全、可控、可审计的 JVM 动态接入机制，是后续 JVMTI Agent、CPU Profiler 和动态探针能力的基础。**