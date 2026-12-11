# JPA-07-001 Rust 总体技术架构规范

| 属性 | 内容 |
|---|---|
| 规范编号 | JPA-07-001 |
| 规范名称 | Rust 总体技术架构规范 |
| 所属体系 | JPA-07 技术架构 |
| 版本 | V1.0 |
| 状态 | 初稿 |
| 技术语言 | Rust |
| 桌面 UI | egui / eframe |
| CLI | clap |
| 异步运行时 | Tokio |
| 元数据存储 | SQLite |
| 数据分析 | Rust 自研分析引擎 |
| 目标平台 | Windows、macOS、Linux |

---

## 1. 概述

### 1.1 编写目的

本规范用于定义 Java/JVM 性能分析与运行时诊断平台的 Rust 总体技术架构，建立统一的工程组织、技术分层、模块边界、运行时体系和依赖约束。

本规范解决以下问题：

1. 如何以 Rust 构建完整的 JVM 性能分析平台。
2. 如何组织采集、解析、数据处理、分析和诊断引擎。
3. 如何统一 Desktop、CLI 和 Agent Skill 三种产品形态。
4. 如何在高并发、大规模性能数据处理场景下控制资源消耗。
5. 如何隔离 JVM 运行时操作与本地分析任务。
6. 如何实现跨 Windows、macOS 和 Linux 的一致性。
7. 如何支持在线诊断、离线文件分析和多源数据关联。
8. 如何保证系统可测试、可扩展、可维护和可演进。

### 1.2 适用范围

本规范适用于：

- JVM 监控与性能数据采集。
- CPU Profiling。
- 内存与 Heap Dump 分析。
- GC Log 与 GC Event 分析。
- 线程和锁分析。
- 方法调用分析。
- 分布式调用链分析。
- JVM 内部事件分析。
- 运行时诊断。
- 性能异常检测。
- 性能根因分析。
- 性能测试与回归分析。
- Agent 智能诊断。
- Desktop、CLI 和 Agent Skill 产品实现。

### 1.3 规范定位

本规范属于技术架构总纲。

下级规范负责具体技术实现：

| 规范 | 负责内容 |
|---|---|
| JPA-07-001 | Rust 总体技术架构 |
| JPA-07-002 | 核心引擎模块 |
| JPA-07-003 | 采集适配器 |
| JPA-07-004 | 解析器 |
| JPA-07-005 | 数据存储 |
| JPA-07-006 | 并发与任务调度 |
| JPA-07-007 | 跨平台兼容 |
| JPA-07-008 | 性能与资源控制 |
| JPA-07-009 | 测试与质量保障 |
| JPA-07-010 | 构建、发布与升级 |

本规范不替代 JPA-03 采集规范、JPA-04 分析引擎规范和 JPA-05 运行时诊断与安全规范。

---

## 2. 总体技术架构原则

### 2.1 核心原则

#### 2.1.1 Rust Native First

核心业务逻辑必须优先采用 Rust 实现。

包括：

- 数据采集适配。
- 文件解析。
- 数据标准化。
- 事件处理。
- 性能指标计算。
- Profile 分析。
- 对象图分析。
- Trace 关联。
- 异常检测。
- 根因分析。
- 任务调度。
- 数据持久化。

不得将核心分析能力依赖于外部 Python 脚本或必须安装的 JVM 应用程序。

允许通过外部工具和 JVM 组件扩展采集能力，但不得将其作为核心分析引擎的运行前提。

#### 2.1.2 Core Independence

核心分析引擎必须与产品界面、CLI 命令和 Agent 交互层解耦。

核心引擎不得直接依赖：

- egui。
- eframe。
- clap。
- Desktop UI 状态。
- CLI 参数解析。
- Agent 对话协议。
- 特定 LLM 服务。
- 特定 MCP Server 实现。

核心引擎通过稳定的 Rust API 暴露能力。

#### 2.1.3 Unified Application Architecture

Desktop、CLI 和 Agent Skill 必须共享统一的应用服务和领域能力。

不同产品入口不能各自实现独立的分析逻辑。

#### 2.1.4 Evidence-Driven Analysis

所有诊断结论必须建立在可追溯的分析证据之上。

技术实现必须保留：

- 原始数据来源。
- 解析器版本。
- 采集方式。
- 采集时间。
- 数据时间精度。
- 数据完整性。
- 数据质量。
- 关联方式。
- 关联置信度。
- 分析算法版本。
- 分析结果来源。

不得将推断结果伪装成直接观测事实。

#### 2.1.5 Resource-Bounded Processing

所有可能消耗大量资源的处理过程必须具备资源预算。

包括：

- Heap Dump 解析。
- 大规模 JFR 解析。
- CPU Profile 聚合。
- 对象引用图构建。
- 支配树计算。
- Trace 数据关联。
- 火焰图生成。
- 全量方法调用分析。

至少支持内存、CPU、磁盘、并发度和执行时间约束。

#### 2.1.6 Online and Offline Unified

在线诊断和离线分析应共享统一的数据模型和分析引擎。

两种模式只在数据获取方式、任务生命周期和安全控制方面存在差异。

---

## 3. 总体技术架构

### 3.1 架构分层

系统采用分层、模块化、领域驱动的架构。

总体分为八个层次：

1. 产品入口层。
2. 应用服务层。
3. 领域模型层。
4. 核心分析引擎层。
5. 数据采集与解析层。
6. 数据访问层。
7. 基础设施层。
8. 外部运行环境层。

### 3.2 总体架构图

```mermaid
flowchart TB
    subgraph Entry["产品入口层"]
        Desktop["Desktop<br/>egui / eframe"]
        CLI["CLI<br/>clap"]
        Skill["Agent Skill"]
    end

    subgraph App["应用服务层"]
        API["Application Facade"]
        Query["Query Services"]
        Command["Command Services"]
        Task["Task Application Service"]
        Report["Report Application Service"]
    end

    subgraph Domain["领域模型层"]
        JVM["JVM Domain"]
        Profile["Profile Domain"]
        Memory["Memory Domain"]
        Trace["Trace Domain"]
        Diagnostic["Diagnostic Domain"]
        Evidence["Evidence Domain"]
    end

    subgraph Engine["核心分析引擎层"]
        Event["Event Engine"]
        CPU["CPU Analysis"]
        Heap["Memory Analysis"]
        GC["GC Analysis"]
        Thread["Thread / Lock Analysis"]
        TraceEngine["Trace Analysis"]
        Anomaly["Anomaly Detection"]
        RCA["Root Cause Analysis"]
    end

    subgraph Adapter["采集与解析层"]
        JMX["JMX Adapter"]
        JFR["JFR Adapter"]
        HPROF["HPROF Parser"]
        GCLog["GC Log Parser"]
        Profiler["Profiler Adapter"]
        OTel["OpenTelemetry Adapter"]
        Attach["Attach / Diagnostic Adapter"]
    end

    subgraph Storage["数据访问层"]
        Repository["Repository"]
        SQLite["SQLite"]
        Columnar["Columnar Storage"]
        File["Raw File Storage"]
    end

    subgraph Infra["基础设施层"]
        Runtime["Runtime / Tokio"]
        Security["Security / Audit"]
        Config["Configuration"]
        Logging["Logging / Telemetry"]
        Platform["Platform Abstraction"]
    end

    subgraph External["外部运行环境"]
        JVMRuntime["Target JVM"]
        OS["Operating System"]
        ExternalFiles["JFR / HPROF / GC Log / OTLP"]
    end

    Desktop --> API
    CLI --> API
    Skill --> API

    API --> Query
    API --> Command
    API --> Task
    API --> Report

    Query --> Domain
    Command --> Domain
    Task --> Engine

    Engine --> Domain
    Engine --> Adapter
    Engine --> Storage

    Adapter --> JVMRuntime
    Adapter --> ExternalFiles
    Storage --> SQLite
    Storage --> Columnar
    Storage --> File

    Infra --> Engine
    Infra --> Adapter
    Infra --> Storage
    Platform --> OS
```

### 3.3 架构分层职责

| 层次 | 核心职责 | 主要技术 |
|---|---|---|
| 产品入口层 | 用户交互与外部接入 | egui、clap、Skill |
| 应用服务层 | 用例编排与事务边界 | Rust Application Service |
| 领域模型层 | 核心业务概念和约束 | Rust Domain Model |
| 分析引擎层 | 性能数据计算和诊断 | Rust Analysis Engine |
| 采集解析层 | JVM 数据接入和解析 | Rust Adapter / Parser |
| 数据访问层 | 数据持久化和检索 | SQLite、文件、列式存储 |
| 基础设施层 | 并发、安全、配置和日志 | Tokio、Tracing |
| 外部环境层 | JVM、操作系统和外部数据源 | HotSpot、JMX、JFR 等 |

---

## 4. Rust 技术栈

### 4.1 基础技术栈

| 技术领域 | 技术选型 | 用途 |
|---|---|---|
| 编程语言 | Rust | 核心开发语言 |
| Edition | Rust 2024 | 工程标准 |
| 桌面框架 | egui / eframe | Desktop |
| CLI | clap | 命令行 |
| 异步运行时 | Tokio | 异步任务 |
| 序列化 | serde | 数据序列化 |
| 错误处理 | thiserror | 库级错误 |
| 错误上下文 | anyhow | 应用级错误上下文 |
| 日志 | tracing | 结构化日志 |
| 日志订阅 | tracing-subscriber | 日志输出 |
| 数据库 | rusqlite 或 sqlx | SQLite 访问 |
| 文件系统 | std::fs / tokio::fs | 文件处理 |
| 时间处理 | time 或 chrono | 时间模型 |
| 并行计算 | Rayon | CPU 密集任务 |
| 命令行补全 | clap_complete | CLI 补全 |
| 配置 | serde + TOML | 配置管理 |
| 测试 | cargo test | 单元和集成测试 |

具体依赖版本应在工程初始化时统一锁定，并通过 Cargo.lock 保证构建一致性。

### 4.2 技术选型约束

#### 4.2.1 egui / eframe

用于构建原生桌面应用。

要求：

- 不将 UI 状态作为领域状态。
- 不在 UI 线程执行耗时解析任务。
- 不直接访问数据库底层。
- 通过应用服务访问数据。
- 使用异步任务和消息机制传递结果。
- 大规模数据采用分页、分段和增量加载。

#### 4.2.2 Tokio

用于：

- 异步 I/O。
- JVM 连接管理。
- 网络通信。
- 后台任务调度。
- 任务取消。
- 异步数据流。
- 多源采集协调。

不应将 Tokio 作为所有 CPU 密集型任务的执行环境。

#### 4.2.3 Rayon

用于：

- 大规模事件计算。
- Profile 聚合。
- 对象图计算。
- 支配树构建。
- 大规模统计分析。
- 独立数据分区并行处理。

Tokio 与 Rayon 必须通过明确的任务边界协作，避免在 Tokio Worker 上执行长时间 CPU 密集计算。

#### 4.2.4 SQLite

SQLite 用于：

- 项目元数据。
- JVM 实例信息。
- 诊断任务。
- 分析任务。
- 数据集索引。
- 报告元数据。
- 用户配置。
- 审计记录。
- 基线和比较结果。

不应将 SQLite 作为所有高频原始事件的唯一存储方式。

---

## 5. 核心模块体系

### 5.1 模块划分

系统采用 Workspace 组织多个 Rust Crate。

建议初始模块：

```text
jpa/
├── Cargo.toml
├── Cargo.lock
│
├── crates/
│   ├── jpa-kernel/
│   ├── jpa-domain/
│   ├── jpa-application/
│   ├── jpa-engine/
│   ├── jpa-collector/
│   ├── jpa-parser/
│   ├── jpa-storage/
│   ├── jpa-runtime/
│   ├── jpa-security/
│   ├── jpa-audit/
│   ├── jpa-report/
│   ├── jpa-agent/
│   │
│   ├── jpa-adapter-jmx/
│   ├── jpa-adapter-jfr/
│   ├── jpa-adapter-profiler/
│   ├── jpa-adapter-otel/
│   ├── jpa-adapter-attach/
│   │
│   ├── jpa-parser-hprof/
│   ├── jpa-parser-gc-log/
│   ├── jpa-parser-thread-dump/
│   ├── jpa-parser-jfr/
│   │
│   ├── jpa-storage-sqlite/
│   ├── jpa-storage-columnar/
│   ├── jpa-storage-filesystem/
│   │
│   ├── jpa-cli/
│   └── jpa-desktop/
│
├── tests/
├── fixtures/
├── benches/
└── docs/
```

该结构为逻辑初始方案，不意味着每个目录都必须在第一阶段独立实现。

### 5.2 模块职责

| Crate | 职责 |
|---|---|
| jpa-kernel | 基础类型、标识符、时间、错误、通用契约 |
| jpa-domain | 领域实体、值对象、领域规则 |
| jpa-application | 用例、命令、查询和应用服务 |
| jpa-engine | 分析算法和分析引擎 |
| jpa-collector | 统一采集接口和采集生命周期 |
| jpa-parser | 解析器公共接口 |
| jpa-storage | 存储抽象和数据访问契约 |
| jpa-runtime | 运行时、任务调度和资源控制 |
| jpa-security | 权限、授权和安全策略 |
| jpa-audit | 诊断操作审计 |
| jpa-report | 报告模型、模板和导出 |
| jpa-agent | Agent 能力编排和工具契约 |
| jpa-cli | 命令行入口 |
| jpa-desktop | 桌面入口 |

具体分析模块可以在 JPA-07-002 中进一步细分。

### 5.3 模块边界原则

每个 Crate 必须具有明确的职责边界。

禁止：

- UI 直接调用 SQLite。
- CLI 直接实现分析算法。
- Agent 直接访问分析引擎内部结构。
- Parser 直接生成最终诊断结论。
- Collector 直接操作报告模型。
- Domain 依赖具体存储实现。
- Engine 依赖 Desktop 或 CLI。
- Application Service 直接执行未授权的 JVM 操作。

### 5.4 模块依赖关系

```mermaid
flowchart TB
    Desktop["jpa-desktop"]
    CLI["jpa-cli"]
    Agent["jpa-agent"]

    Application["jpa-application"]
    Domain["jpa-domain"]
    Kernel["jpa-kernel"]

    Engine["jpa-engine"]
    Collector["jpa-collector"]
    Parser["jpa-parser"]
    Storage["jpa-storage"]
    Runtime["jpa-runtime"]

    Adapter["JVM Adapters"]
    ParserImpl["Parser Implementations"]
    StorageImpl["Storage Implementations"]

    Desktop --> Application
    CLI --> Application
    Agent --> Application

    Application --> Domain
    Application --> Engine
    Application --> Collector
    Application --> Storage
    Application --> Runtime

    Engine --> Domain
    Engine --> Kernel
    Collector --> Domain
    Parser --> Kernel
    Storage --> Kernel

    Adapter --> Collector
    ParserImpl --> Parser
    StorageImpl --> Storage

    Domain --> Kernel
```

依赖必须遵循从入口向核心的单向原则。

具体依赖方向应由 Cargo workspace 和 Crate 接口共同约束。

---

## 6. 统一应用服务架构

### 6.1 设计目标

Desktop、CLI 和 Agent Skill 共享同一组 Application Service。

例如：

```rust
pub trait JvmApplicationService {
    async fn list_instances(
        &self,
    ) -> Result<Vec<JvmInstanceSummary>, ApplicationError>;

    async fn inspect_instance(
        &self,
        instance_id: JvmInstanceId,
    ) -> Result<JvmInstanceDetail, ApplicationError>;
}
```

该示例用于表达接口风格。实际异步 Trait 的实现方式应结合所选 Rust 版本和对象安全要求确定。

### 6.2 应用服务分类

| 服务 | 职责 |
|---|---|
| JVM Application Service | JVM 实例管理 |
| Monitoring Application Service | 监控任务 |
| Profiling Application Service | Profile 任务 |
| Memory Application Service | 内存分析 |
| GC Application Service | GC 分析 |
| Thread Application Service | 线程分析 |
| Lock Application Service | 锁分析 |
| Method Application Service | 方法分析 |
| Trace Application Service | 调用链分析 |
| Diagnostic Application Service | 在线诊断 |
| Investigation Application Service | 根因分析 |
| Test Application Service | 性能测试 |
| Report Application Service | 报告生成 |
| Agent Application Service | Agent 工具编排 |

### 6.3 命令与查询分离

应用服务采用 Command / Query 分离。

Command 示例：

- StartProfiling。
- StopProfiling。
- CreateDiagnosticTask。
- ImportHeapDump。
- RunRootCauseAnalysis。
- GenerateReport。

Query 示例：

- ListJvmInstances。
- GetCpuProfile。
- GetHeapOverview。
- QueryGcEvents。
- GetThreadStates。
- QueryTrace。
- GetDiagnosticEvidence。

Command 负责改变系统状态。

Query 负责读取分析结果和业务状态。

不要求所有场景都采用独立数据库或完整 CQRS 基础设施。

---

## 7. 统一数据流架构

### 7.1 数据处理主流程

```mermaid
flowchart LR
    Source["Data Sources"]
    Adapter["Collector Adapters"]
    Parser["Parsers"]
    Normalize["Normalization"]
    Event["Unified Event Model"]
    Store["Storage"]
    Engine["Analysis Engine"]
    Finding["Findings"]
    Evidence["Evidence"]
    Report["Reports"]

    Source --> Adapter
    Adapter --> Parser
    Parser --> Normalize
    Normalize --> Event
    Event --> Store
    Event --> Engine
    Engine --> Finding
    Engine --> Evidence
    Finding --> Report
    Evidence --> Report
```

### 7.2 数据处理阶段

| 阶段 | 输入 | 输出 |
|---|---|---|
| Source | JVM 或文件 | 原始数据 |
| Collection | 连接或采集结果 | Raw Data |
| Parsing | 原始字节或记录 | Parsed Records |
| Normalization | Parsed Records | Canonical Data |
| Storage | Canonical Data | 持久化数据 |
| Analysis | Canonical Data | Analysis Results |
| Diagnosis | Findings + Evidence | Root Cause Candidates |
| Reporting | Analysis Results | Report Document |

### 7.3 原始数据与标准化数据

必须区分：

- Raw Data：原始采集数据。
- Parsed Data：完成语法解析的数据。
- Canonical Data：统一领域模型数据。
- Derived Data：计算产生的数据。
- Finding：分析发现。
- Evidence：支持或反驳结论的证据。
- Diagnosis：诊断结论及其置信度。

禁止覆盖原始数据。

解析失败、部分解析和数据损坏必须保留相应状态。

### 7.4 数据血缘

每一份分析结果必须能够追溯到输入数据。

至少保留：

- Dataset ID。
- Source ID。
- Collection Session ID。
- Parser ID。
- Parser Version。
- Analysis Engine Version。
- Input Data Range。
- Processing Time。
- Data Quality。
- Derivation Metadata。

---

## 8. 并发与运行时模型

### 8.1 总体模型

采用混合并发架构：

- Tokio：异步 I/O 和任务协调。
- Rayon：CPU 密集型并行计算。
- Dedicated Threads：需要隔离的长时间任务。
- Channels：任务间消息通信。
- Bounded Queues：背压控制。

### 8.2 并发模型

```mermaid
flowchart TB
    App["Application Service"]

    subgraph Tokio["Tokio Runtime"]
        IO["Async I/O"]
        Network["Network Connections"]
        Collector["Collection Tasks"]
        Coordinator["Task Coordinator"]
    end

    subgraph CPU["CPU Worker Pool"]
        Rayon["Rayon Thread Pool"]
        Profile["Profile Analysis"]
        Heap["Heap Graph Analysis"]
        Event["Event Aggregation"]
    end

    subgraph Isolated["Dedicated Workers"]
        Parser["Large File Parser"]
        Export["Report Export"]
    end

    App --> Coordinator
    Coordinator --> IO
    Coordinator --> Collector
    Coordinator --> Rayon
    Rayon --> Profile
    Rayon --> Heap
    Rayon --> Event
    Coordinator --> Parser
    Coordinator --> Export
```

### 8.3 任务隔离

以下任务必须考虑独立执行环境：

- 超大 HPROF 解析。
- 大规模 JFR 解析。
- 大型对象图构建。
- 长时间 Profile 聚合。
- 大规模 Trace 查询。
- 报告导出。

任务执行必须支持：

- Cancellation。
- Timeout。
- Progress。
- Resource Budget。
- Failure Recovery。
- Task State Persistence。

### 8.4 背压机制

采集速度高于处理速度时，系统必须具备背压能力。

允许的处理方式：

1. 暂停或降低采集速率。
2. 增大有限缓冲区。
3. 使用磁盘暂存。
4. 按优先级丢弃允许丢弃的数据。
5. 降低非关键分析任务并发度。

所有数据丢弃行为必须被记录。

不得将丢失数据静默处理为正常数据。

---

## 9. 在线诊断与离线分析技术架构

### 9.1 统一核心

在线诊断和离线分析共享：

- 领域模型。
- 数据标准化。
- 分析引擎。
- 异常检测。
- 根因分析。
- 证据体系。
- 报告模型。

### 9.2 在线模式

在线模式涉及：

- JVM 连接。
- JMX。
- JFR。
- Attach。
- Profiler。
- 动态诊断。
- 运行时安全控制。

必须支持操作授权、任务超时、资源预算和审计。

### 9.3 离线模式

离线模式涉及：

- JFR 文件。
- HPROF 文件。
- GC Log。
- Thread Dump。
- Profile 文件。
- Trace 数据。
- 历史监控数据。

离线分析不应要求目标 JVM 仍然运行。

### 9.4 模式差异

| 维度 | 在线诊断 | 离线分析 |
|---|---|---|
| 数据来源 | 运行中的 JVM | 历史文件或数据集 |
| 数据获取 | 连接、采集、Attach | 文件导入 |
| 安全风险 | 可能影响目标 JVM | 主要影响分析环境 |
| 数据完整性 | 受采集过程影响 | 受文件完整性影响 |
| 资源影响 | 目标 JVM 与本机 | 主要为本机 |
| 可重复性 | 受运行环境影响 | 可基于相同数据重放 |

---

## 10. 安全架构

### 10.1 安全原则

系统必须将诊断能力视为具有潜在生产影响的操作能力。

安全控制不能仅依靠 UI 提示。

### 10.2 安全层次

1. 用户身份和本地访问控制。
2. JVM 目标授权。
3. 操作级权限控制。
4. 诊断级别控制。
5. 资源预算控制。
6. 操作审计。
7. 敏感数据保护。
8. 文件导入安全。
9. Agent 工具调用安全。

### 10.3 高风险操作

以下操作必须有明确授权机制：

- Heap Dump 生成。
- 高频 CPU Profiling。
- 动态方法追踪。
- 字节码增强。
- JVMTI Agent 加载。
- Attach 操作。
- 大规模事件采集。
- 可能影响生产 JVM 的诊断动作。

### 10.4 安全架构边界

```mermaid
flowchart TB
    User["User / Agent"]
    Authorization["Authorization"]
    Policy["Security Policy"]
    Budget["Resource Budget"]
    Audit["Audit"]
    Action["Diagnostic Action"]
    JVM["Target JVM"]

    User --> Authorization
    Authorization --> Policy
    Policy --> Budget
    Budget --> Audit
    Audit --> Action
    Action --> JVM
```

所有诊断操作必须经过统一安全策略检查。

---

## 11. 数据存储技术架构

### 11.1 存储分层

采用元数据与大规模分析数据分离的存储方案。

| 存储类型 | 主要用途 |
|---|---|
| SQLite | 项目、任务、索引、配置、报告元数据 |
| Raw File Storage | 原始 JFR、HPROF、GC Log 等 |
| Columnar Storage | 大规模事件、采样和时间序列 |
| Cache | 临时聚合结果和查询缓存 |
| Temporary Storage | 解析中间数据 |

### 11.2 存储原则

- 原始文件只读保留。
- 分析结果与原始数据分离。
- 大型数据不默认全部加载到内存。
- 支持增量解析。
- 支持分区和索引。
- 支持数据集版本。
- 支持分析任务恢复。
- 支持数据清理和保留策略。

具体格式和数据库选型由 JPA-07-005 规定。

---

## 12. Agent 技术架构

### 12.1 Agent 定位

Agent 是产品的智能交互和诊断编排能力。

Agent 不负责替代确定性分析引擎。

### 12.2 Agent 架构

```mermaid
flowchart TB
    User["User"]
    Agent["Agent Orchestrator"]
    Planner["Task Planner"]
    Skills["Agent Skills"]
    Tools["Tool Contracts"]
    Application["Application Services"]
    Engine["Analysis Engine"]
    Evidence["Evidence Store"]
    Result["Diagnostic Result"]

    User --> Agent
    Agent --> Planner
    Planner --> Skills
    Skills --> Tools
    Tools --> Application
    Application --> Engine
    Engine --> Evidence
    Evidence --> Result
    Result --> Agent
```

### 12.3 Agent 技术边界

Agent 可以：

- 理解诊断意图。
- 规划分析任务。
- 选择分析能力。
- 调用应用服务。
- 阅读分析证据。
- 管理分析假设。
- 生成诊断解释。
- 组织验证计划。

Agent 不得：

- 绕过授权直接操作 JVM。
- 任意访问文件系统。
- 直接执行不受控 Shell 命令。
- 修改原始采集数据。
- 将未经验证的推断标记为事实。
- 直接绕过核心分析引擎生成确定性指标。

---

## 13. 可观测性与内部诊断

### 13.1 系统自身可观测性

性能分析工具自身也必须具备运行时可观测性。

至少采集：

- CPU Usage。
- Memory Usage。
- Thread Count。
- Task Count。
- Queue Length。
- Processing Throughput。
- Parsing Throughput。
- Data Loss Count。
- Cache Hit Ratio。
- Storage I/O。
- Analysis Duration。

### 13.2 结构化日志

日志必须采用结构化方式。

建议字段：

- timestamp
- level
- component
- operation
- task_id
- dataset_id
- correlation_id
- duration
- status
- error_code

不得默认将完整 JVM 业务数据、请求内容或敏感 Trace 属性写入普通日志。

### 13.3 内部 Trace

内部任务可使用统一 correlation_id 和 task_id 进行关联。

需要注意：系统内部 Trace 与被分析 JVM 的分布式 Trace 是不同的数据域，不能混用 Trace ID 命名空间。

---

## 14. 跨平台技术原则

### 14.1 目标平台

- Windows x86_64。
- Windows ARM64（后续适配）。
- macOS Apple Silicon。
- macOS Intel（兼容性评估后决定）。
- Linux x86_64。
- Linux ARM64。

### 14.2 平台抽象

涉及以下操作必须通过 Platform Adapter：

- 进程枚举。
- 进程信息获取。
- 进程权限检测。
- JVM 进程识别。
- Attach 支持检测。
- 动态库加载。
- 信号与进程控制。
- 文件系统行为。
- 系统资源查询。

不得在业务层直接散布平台相关条件编译代码。

### 14.3 JVM 兼容性

必须区分：

- Java 版本。
- JVM 实现。
- 操作系统。
- CPU 架构。
- JVM 启动参数。
- 容器环境。
- 诊断接口可用性。

HotSpot 为第一优先级。

其他 JVM 实现应通过 Adapter 逐步支持，不能默认所有 JVM 都支持相同 Attach、JFR、JVMTI 和管理接口。

---

## 15. 错误处理规范

### 15.1 错误分类

| 类型 | 示例 |
|---|---|
| ConfigurationError | 配置错误 |
| ValidationError | 参数不合法 |
| PermissionError | 权限不足 |
| ConnectionError | JVM 连接失败 |
| CollectionError | 采集失败 |
| ParsingError | 文件解析失败 |
| DataQualityError | 数据质量异常 |
| AnalysisError | 分析失败 |
| StorageError | 存储失败 |
| ResourceError | 资源预算超限 |
| CancellationError | 任务取消 |
| PlatformError | 平台能力不可用 |
| InternalError | 内部错误 |

### 15.2 错误上下文

错误信息必须提供：

- 错误分类。
- 错误代码。
- 用户可理解的描述。
- 内部上下文。
- 关联任务。
- 原始错误来源。
- 是否可重试。
- 推荐恢复方式。

### 15.3 错误处理原则

- 库层使用结构化错误类型。
- 应用层补充上下文。
- 不允许无意义地吞掉错误。
- 不允许将部分解析成功伪装成完整成功。
- 资源不足必须明确报告。
- 取消任务不能被记录为普通失败。
- 对不支持的 JVM 能力应明确返回能力不可用，而不是伪造默认值。

---

## 16. 配置管理

### 16.1 配置范围

包括：

- 系统配置。
- 数据存储配置。
- 采集配置。
- 分析配置。
- 并发配置。
- 资源预算配置。
- JVM 连接配置。
- 安全配置。
- 日志配置。
- Agent 配置。

### 16.2 配置来源优先级

建议采用：

1. 内部默认值。
2. 用户级配置。
3. 项目级配置。
4. 当前命令或任务参数。

高风险安全策略不得被普通任务参数无条件覆盖。

### 16.3 配置校验

配置加载后必须经过统一验证。

包括：

- 类型检查。
- 范围检查。
- 路径检查。
- 资源预算检查。
- 平台能力检查。
- 配置版本兼容检查。

---

## 17. 工程质量约束

### 17.1 Rust 工程规范

必须执行：

- rustfmt。
- Clippy。
- Cargo Test。
- Cargo Audit 或等效依赖安全检查。
- 依赖版本锁定。
- Workspace 统一管理。
- 文档测试。
- 必要的 Benchmark。

### 17.2 Unsafe 使用

核心业务逻辑应优先采用 Safe Rust。

Unsafe 仅允许用于明确必要的系统接口、FFI 和性能敏感底层操作。

每处 Unsafe 必须：

- 说明使用原因。
- 明确安全不变量。
- 具备边界验证。
- 具有针对性测试。
- 尽可能缩小作用范围。

### 17.3 FFI

与 JVM 原生接口交互时，必须建立独立 FFI 边界。

禁止在领域模型中暴露 JNI/JVMTI 原始指针。

FFI 层负责：

- 指针有效性。
- 生命周期。
- 内存所有权。
- ABI 兼容性。
- 线程安全。
- 异常和错误转换。

---

## 18. 技术演进原则

### 18.1 渐进式模块化

第一阶段不要求将所有模块拆分成独立进程。

优先采用：

- 单一 Desktop 进程。
- 单一 CLI 进程。
- 共享核心 Crate。
- 独立任务执行边界。
- 必要时隔离高风险或高内存任务。

### 18.2 进程隔离演进

以下情况可以考虑独立 Worker Process：

- 大型 HPROF 分析需要独立内存预算。
- 第三方 Profiler 存在崩溃风险。
- 需要隔离不可信输入。
- 需要独立控制诊断任务生命周期。
- 多任务并行需要故障隔离。

是否拆分进程必须基于实际资源、稳定性和部署需求决定。

### 18.3 插件扩展

采集器、解析器和存储适配器应采用明确接口。

初期优先采用静态编译注册。

动态插件机制属于后续演进能力，不应在第一阶段引入不必要的 ABI 和安全复杂度。

---

## 19. 关键架构决策

| 决策编号 | 决策事项 | 结论 |
|---|---|---|
| ADR-JPA-001 | 核心语言 | Rust |
| ADR-JPA-002 | 桌面 UI | egui / eframe |
| ADR-JPA-003 | CLI | clap |
| ADR-JPA-004 | 异步运行时 | Tokio |
| ADR-JPA-005 | CPU 并行 | Rayon |
| ADR-JPA-006 | 元数据存储 | SQLite |
| ADR-JPA-007 | 产品架构 | Desktop + CLI + Agent Skill |
| ADR-JPA-008 | 应用架构 | 统一 Application Service |
| ADR-JPA-009 | 分析架构 | 统一分析引擎 |
| ADR-JPA-010 | 数据架构 | 原始数据、标准化数据、分析结果分层 |
| ADR-JPA-011 | 运行模式 | 在线与离线统一 |
| ADR-JPA-012 | 安全架构 | 统一授权、资源控制和审计 |
| ADR-JPA-013 | 并发架构 | Tokio + Rayon + 隔离 Worker |
| ADR-JPA-014 | 存储架构 | 元数据与大规模原始数据分离 |
| ADR-JPA-015 | Agent 定位 | 智能编排，不替代确定性分析 |

---

## 20. 验收标准

### 20.1 架构验收

- [ ] 建立 Rust Workspace。
- [ ] 建立统一 Crate 依赖关系。
- [ ] Desktop、CLI 共享应用服务。
- [ ] Agent Skill 通过受控工具契约访问能力。
- [ ] 核心分析引擎不依赖 UI。
- [ ] 领域模型不依赖具体存储实现。
- [ ] 在线和离线模式共享数据模型。
- [ ] 建立统一错误模型。
- [ ] 建立统一配置模型。

### 20.2 运行时验收

- [ ] Tokio 异步任务运行正常。
- [ ] Rayon CPU 任务运行正常。
- [ ] 长任务支持取消。
- [ ] 长任务支持进度报告。
- [ ] 任务具有资源预算。
- [ ] 背压机制能够生效。
- [ ] 高内存任务可以隔离执行。

### 20.3 数据验收

- [ ] 原始数据不被覆盖。
- [ ] 标准化数据具有来源信息。
- [ ] 分析结果能够追溯输入数据。
- [ ] 数据质量异常可以表达。
- [ ] 数据不完整时能够明确报告。

### 20.4 安全验收

- [ ] 高风险诊断动作具有授权机制。
- [ ] JVM 操作具有统一安全检查。
- [ ] 诊断操作可以审计。
- [ ] Agent 不能绕过授权。
- [ ] 文件解析具有资源限制。

### 20.5 跨平台验收

- [ ] Windows 编译验证。
- [ ] macOS 编译验证。
- [ ] Linux 编译验证。
- [ ] 平台能力差异可识别。
- [ ] JVM 兼容性能力可检测。

---

## 21. 后续规范衔接

本规范建立总体技术架构，后续按以下顺序展开：

| 顺序 | 规范编号 | 规范名称 |
|---|---|---|
| 1 | JPA-07-002 | 核心引擎模块规范 |
| 2 | JPA-07-003 | 采集适配器技术规范 |
| 3 | JPA-07-004 | 解析器技术规范 |
| 4 | JPA-07-005 | 数据存储技术规范 |
| 5 | JPA-07-006 | 并发与任务调度规范 |
| 6 | JPA-07-007 | 跨平台兼容规范 |
| 7 | JPA-07-008 | 性能与资源控制规范 |
| 8 | JPA-07-009 | 测试与质量保障规范 |
| 9 | JPA-07-010 | 构建、发布与升级规范 |

**本规范结论：**

系统采用 Rust Workspace + 分层模块化架构，以统一领域模型和 Application Service 为核心，建立独立的采集解析体系、分析引擎、数据存储和运行时管理能力。Desktop、CLI 和 Agent Skill 作为统一应用能力的不同入口。

技术架构必须优先保证分析正确性、证据可追溯性、运行安全和资源可控性，而不是过早引入微服务、动态插件或复杂分布式架构。