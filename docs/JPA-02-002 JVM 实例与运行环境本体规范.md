# JPA-02-002 JVM 实例与运行环境本体规范

| 文档属性 | 内容 |
|---|---|
| 文档编号 | JPA-02-002 |
| 文档名称 | JVM 实例与运行环境本体规范 |
| 规范系列 | JPA-02 领域本体与数据模型 |
| 版本 | V1.0 初稿 |
| 状态 | 初稿 |
| 前置规范 | JPA-02-001 |
| 关联业务能力 | PFM-01、PFM-10、PFM-11、PFM-12 |

---

## 1. 编写目的

本规范定义 Java 性能分析平台中 JVM 运行主体及运行环境的领域本体。

建立以下对象的统一语义：

1. Application：应用。
2. Deployment：部署实例。
3. JVMInstance：JVM 运行实例。
4. Process：操作系统进程。
5. Host：物理机或虚拟机。
6. Container：容器实例。
7. RuntimeEnvironment：运行环境。
8. JDKDistribution：JDK 发行版。
9. JVMImplementation：JVM 实现。
10. RuntimeConfiguration：运行配置。
11. EnvironmentSnapshot：环境快照。
12. RuntimeIdentity：运行时身份。

重点解决：

- JVM 实例身份与 PID 的关系。
- JVM 重启后的身份变化。
- 同一应用多个 JVM 实例的组织方式。
- 主机、容器与 JVM 的部署关系。
- JDK 版本与 JVM 实现的区分。
- JVM 启动参数和运行配置的历史变化。
- 运行环境快照与性能数据的关联。
- 在线 JVM 与离线数据资产之间的目标身份映射。

## 2. 设计原则

### 2.1 JVM 实例独立身份原则

JVMInstance 必须具有独立于 PID 的平台身份。

PID 只是操作系统进程在特定主机和生命周期内的标识，不是 JVM 永久身份。

### 2.2 运行生命周期原则

一次 JVM 启动到退出的完整生命周期定义为一个 JVMInstance。

JVM 退出后重新启动，即使使用相同 PID，也必须创建新的 JVMInstance。

### 2.3 部署与运行分离原则

Application、Deployment 和 JVMInstance 是不同概念：

- Application 表示逻辑应用。
- Deployment 表示应用的一次部署或运行部署单元。
- JVMInstance 表示具体 JVM 运行实例。

不能将应用、部署和 JVM 进程混为一体。

### 2.4 环境快照原则

运行环境具有时间属性。

JDK、JVM 参数、容器限制、操作系统配置等信息应保留历史快照，不能仅保留当前值。

### 2.5 证据来源原则

运行环境属性必须标明来源：

- JVM 自身报告。
- 操作系统查询。
- 容器运行时查询。
- 用户输入。
- 平台推断。

不同来源的数据不能无条件视为同等可信。

## 3. 运行主体本体总体结构

### 3.1 顶层概念

| 本体编号 | 概念 | 说明 |
|---|---|---|
| RTE-01 | Application | 逻辑应用 |
| RTE-02 | Deployment | 应用部署 |
| RTE-03 | DeploymentUnit | 部署单元 |
| RTE-04 | JVMInstance | JVM 运行实例 |
| RTE-05 | Process | 操作系统进程 |
| RTE-06 | Host | 主机 |
| RTE-07 | Container | 容器 |
| RTE-08 | RuntimeEnvironment | 运行环境 |
| RTE-09 | JDKDistribution | JDK 发行版 |
| RTE-10 | JVMImplementation | JVM 实现 |
| RTE-11 | RuntimeConfiguration | 运行配置 |
| RTE-12 | EnvironmentSnapshot | 环境快照 |
| RTE-13 | RuntimeIdentity | 运行时身份 |
| RTE-14 | RuntimeLifecycle | 运行生命周期 |

### 3.2 总体关系图

```mermaid
flowchart TD
    APP[Application]
    DEP[Deployment]
    UNIT[DeploymentUnit]
    JVM[JVMInstance]
    PROC[Process]
    HOST[Host]
    CONT[Container]
    ENV[RuntimeEnvironment]
    JDK[JDKDistribution]
    IMPL[JVMImplementation]
    CONFIG[RuntimeConfiguration]
    SNAP[EnvironmentSnapshot]

    APP --> DEP
    DEP --> UNIT
    UNIT --> JVM
    JVM --> PROC
    PROC --> HOST
    PROC --> CONT
    JVM --> ENV
    ENV --> JDK
    ENV --> IMPL
    JVM --> CONFIG
    JVM --> SNAP
    ENV --> SNAP
```

### 3.3 核心关系约束

| 主体 | 关系 | 客体 | 基数 |
|---|---|---|---|
| Application | hasDeployment | Deployment | 1:N |
| Deployment | containsUnit | DeploymentUnit | 1:N |
| DeploymentUnit | runs | JVMInstance | 1:N（时间维度） |
| JVMInstance | associatedWith | Process | 1:1（正常运行期间） |
| Process | runsOn | Host | N:1 |
| Process | runsIn | Container | N:0..1 |
| JVMInstance | usesEnvironment | RuntimeEnvironment | N:1 或 1:N（历史版本） |
| RuntimeEnvironment | usesJDK | JDKDistribution | N:1 |
| RuntimeEnvironment | usesImplementation | JVMImplementation | N:1 |
| JVMInstance | hasConfiguration | RuntimeConfiguration | 1:N（版本历史） |
| JVMInstance | hasSnapshot | EnvironmentSnapshot | 1:N |

所有具有时间变化的关系必须保留有效时间或观测时间。

## 4. Application 本体

### 4.1 定义

Application 表示具有统一业务身份的软件应用。

Application 不代表单个 JVM 进程，也不代表单个部署环境。

例如：

- 订单服务。
- 用户中心。
- 支付服务。
- 批处理系统。
- 独立 Java 桌面应用。

### 4.2 属性

| 属性 | 类型 | 说明 |
|---|---|---|
| applicationId | ID | 平台应用标识 |
| name | String | 应用名称 |
| code | String | 应用编码 |
| description | String | 应用描述 |
| applicationType | Enum | 应用类型 |
| owner | Reference | 责任主体 |
| createdAt | DateTime | 创建时间 |
| status | Enum | 应用状态 |
| tags | Collection | 标签 |

### 4.3 应用类型

- WEB_APPLICATION
- MICROSERVICE
- BATCH_APPLICATION
- SCHEDULED_JOB
- DESKTOP_APPLICATION
- COMMAND_LINE_APPLICATION
- APPLICATION_SERVER
- LIBRARY_HOST
- OTHER

### 4.4 身份约束

Application 的身份不能由进程名称或 JAR 文件名自动决定。

自动发现时允许创建待确认应用实体，但必须标记身份来源和匹配置信度。

## 5. Deployment 本体

### 5.1 定义

Deployment 表示 Application 在某个环境或部署范围内的一次部署组织。

Deployment 用于区分：

- 开发环境。
- 测试环境。
- 预发布环境。
- 生产环境。
- 灾备环境。

### 5.2 属性

| 属性 | 类型 | 说明 |
|---|---|---|
| deploymentId | ID | 部署标识 |
| applicationId | Reference | 所属应用 |
| environmentName | String | 环境名称 |
| deploymentName | String | 部署名称 |
| version | String | 应用版本 |
| deploymentType | Enum | 部署类型 |
| startedAt | DateTime | 部署开始时间 |
| endedAt | DateTime | 部署结束时间 |
| status | Enum | 部署状态 |
| metadata | Object | 扩展信息 |

### 5.3 部署类型

- STANDALONE
- VIRTUAL_MACHINE
- CONTAINER
- CONTAINER_ORCHESTRATED
- SERVERLESS
- HYBRID
- UNKNOWN

### 5.4 版本语义

应用版本、部署版本、JDK 版本和 JVM 版本必须分别保存。

不能用单一 version 字段表达全部版本信息。

## 6. DeploymentUnit 本体

### 6.1 定义

DeploymentUnit 表示部署中的一个可识别运行单元。

一个 Deployment 可以包含多个 DeploymentUnit。

例如：

- 一个 Kubernetes Pod。
- 一个独立应用实例。
- 一个应用服务器节点。
- 一个批处理执行单元。

DeploymentUnit 与 JVMInstance 不必一一对应。

一个 DeploymentUnit 可以运行多个 JVM，具体关系取决于部署模式。

### 6.2 属性

| 属性 | 类型 | 说明 |
|---|---|---|
| deploymentUnitId | ID | 部署单元标识 |
| deploymentId | Reference | 所属部署 |
| name | String | 单元名称 |
| instanceKey | String | 外部实例标识 |
| role | String | 运行角色 |
| status | Enum | 运行状态 |
| validFrom | DateTime | 有效开始时间 |
| validUntil | DateTime | 有效结束时间 |
| source | Object | 来源信息 |

## 7. JVMInstance 本体

### 7.1 定义

JVMInstance 表示一次独立的 JVM 启动和运行生命周期。

它是平台中 JVM 性能分析的核心运行主体。

### 7.2 属性

| 属性 | 类型 | 说明 |
|---|---|---|
| jvmInstanceId | ID | 平台 JVM 实例标识 |
| applicationId | Reference | 所属应用 |
| deploymentId | Reference | 所属部署 |
| deploymentUnitId | Reference | 所属部署单元 |
| processId | Reference | 关联操作系统进程 |
| runtimeIdentityId | Reference | 运行时身份 |
| startupTime | DateTime | JVM 启动时间 |
| shutdownTime | DateTime | JVM 退出时间 |
| observedFirstAt | DateTime | 首次观测时间 |
| observedLastAt | DateTime | 最后观测时间 |
| status | Enum | JVM 状态 |
| runtimeVersion | String | 运行时版本 |
| instanceName | String | 实例名称 |
| source | Object | 身份来源 |

### 7.3 JVM 状态

- DISCOVERED
- STARTING
- RUNNING
- STOPPING
- TERMINATED
- UNREACHABLE
- UNKNOWN

UNREACHABLE 不代表 JVM 已经终止。

平台必须区分连接失败与进程退出。

### 7.4 JVM 实例生命周期

```mermaid
stateDiagram-v2
    [*] --> DISCOVERED
    DISCOVERED --> STARTING
    STARTING --> RUNNING
    RUNNING --> STOPPING
    STOPPING --> TERMINATED
    RUNNING --> UNREACHABLE
    UNREACHABLE --> RUNNING
    UNREACHABLE --> TERMINATED
    TERMINATED --> [*]
```

### 7.5 JVM 身份唯一性

平台为每次 JVM 生命周期生成独立 jvmInstanceId。

推荐采用 UUIDv7 或同等具有全局唯一性和时间排序能力的标识。

禁止使用 PID 直接作为 jvmInstanceId。

### 7.6 JVM 重启约束

以下情况必须创建新的 JVMInstance：

- JVM 正常退出后重新启动。
- JVM 崩溃后重新启动。
- 容器重启导致 JVM 进程重新创建。
- 进程身份被确认发生变化。

PID 相同不代表 JVMInstance 相同。

## 8. Process 本体

### 8.1 定义

Process 表示操作系统中的进程实体。

### 8.2 属性

| 属性 | 类型 | 说明 |
|---|---|---|
| processId | ID | 平台进程实体标识 |
| pid | Integer | 操作系统 PID |
| processStartTime | DateTime | 进程启动时间 |
| executable | String | 可执行文件 |
| commandLine | String | 启动命令 |
| userId | String | 操作系统用户标识 |
| parentPid | Integer | 父进程 PID |
| namespaceId | String | 进程命名空间 |
| hostId | Reference | 所属主机 |
| containerId | Reference | 所属容器 |

### 8.3 进程身份

进程身份至少应综合：

- Host。
- PID。
- Process Start Time。
- PID Namespace。
- 可用的系统进程唯一标识。

在 Linux 环境中，可以使用 `/proc` 提供的进程信息辅助识别。

进程启动时间应采用足以识别 PID 复用的精度和来源。

### 8.4 JVM 与 Process

正常情况下，一个 HotSpot JVMInstance 对应一个主要操作系统进程。

但不能假定 JVM 所有运行时活动都仅发生在该进程的普通 Java 线程中。

Native Library、外部进程和远程服务应根据实际观测关系独立建模。

## 9. Host 本体

### 9.1 定义

Host 表示承载 Java 进程的计算节点，可以是：

- 物理服务器。
- 虚拟机。
- 云主机。
- 本地开发机器。

### 9.2 属性

| 属性 | 类型 | 说明 |
|---|---|---|
| hostId | ID | 平台主机标识 |
| hostname | String | 主机名 |
| machineId | String | 主机机器标识 |
| osFamily | Enum | 操作系统类型 |
| osName | String | 操作系统名称 |
| osVersion | String | 操作系统版本 |
| architecture | String | CPU 架构 |
| cpuModel | String | CPU 型号 |
| logicalCpuCount | Integer | 逻辑 CPU 数量 |
| memoryCapacity | Integer | 物理内存容量 |
| timezone | String | 时区 |
| bootTime | DateTime | 系统启动时间 |

### 9.3 主机身份

主机名可能发生变化，不能单独作为稳定身份。

machineId 可能因镜像克隆或虚拟机复制而重复，应结合其他信息判断。

平台应保留身份来源和冲突状态。

### 9.4 主机资源属性

必须区分：

- 主机物理 CPU 容量。
- 主机逻辑 CPU 数量。
- 容器 CPU 配额。
- JVM 可见处理器数量。
- JVM 实际可用 CPU 资源。

不能将上述概念视为同一个值。

## 10. Container 本体

### 10.1 定义

Container 表示容器运行时创建的隔离运行单元。

支持：

- Docker。
- containerd。
- CRI-O。
- Kubernetes Pod。
- 其他 OCI 兼容运行环境。

### 10.2 属性

| 属性 | 类型 | 说明 |
|---|---|---|
| containerId | ID | 平台容器标识 |
| runtimeContainerId | String | 容器运行时标识 |
| containerName | String | 容器名称 |
| image | String | 镜像名称 |
| imageDigest | String | 镜像摘要 |
| podId | String | Pod 标识 |
| namespace | String | Kubernetes Namespace |
| nodeName | String | 所属节点 |
| cpuQuota | Number | CPU 配额 |
| cpuShares | Number | CPU 权重 |
| memoryLimit | Number | 内存限制 |
| cgroupVersion | String | cgroup 版本 |
| startedAt | DateTime | 启动时间 |
| stoppedAt | DateTime | 结束时间 |

### 10.3 容器身份

容器名称可能重复。

容器 ID 应结合容器运行时和节点命名空间识别。

容器重建后必须建立新的容器运行实例身份，即使镜像、名称和配置完全相同。

### 10.4 Pod 与 Container

Kubernetes Pod 和 Container 不是同一个概念。

一个 Pod 可以包含多个容器。

JVMInstance 必须关联实际运行 JVM 的容器，而不能仅关联 Pod 名称。

### 10.5 资源限制语义

必须区分：

- Host Capacity。
- Container Limit。
- Container Request。
- JVM Visible Resource。
- Actual Resource Usage。

CPU 配额、内存限制和 JVM 感知资源可能不一致。

## 11. RuntimeEnvironment 本体

### 11.1 定义

RuntimeEnvironment 表示 JVM 运行所依赖的软件、硬件和操作系统环境的语义集合。

### 11.2 环境组成

```text
RuntimeEnvironment
├── HardwareEnvironment
│   ├── CPU Architecture
│   ├── CPU Model
│   └── Memory Capacity
├── OperatingSystemEnvironment
│   ├── OS Family
│   ├── OS Version
│   ├── Kernel Version
│   └── System Limits
├── JavaEnvironment
│   ├── JDK Distribution
│   ├── JDK Version
│   ├── JVM Implementation
│   └── JVM Version
├── ContainerEnvironment
│   ├── Container Runtime
│   ├── CPU Limit
│   └── Memory Limit
└── RuntimeConfiguration
    ├── JVM Arguments
    ├── System Properties
    ├── Environment Variables
    └── Runtime Flags
```

### 11.3 环境属性

| 属性 | 说明 |
|---|---|
| environmentId | 环境标识 |
| osEnvironment | 操作系统环境 |
| hardwareEnvironment | 硬件环境 |
| javaEnvironment | Java 环境 |
| containerEnvironment | 容器环境 |
| architecture | CPU 架构 |
| timezone | 时区 |
| locale | 区域设置 |
| environmentFingerprint | 环境指纹 |

### 11.4 环境指纹

环境指纹用于辅助比较两个运行环境的相似性。

指纹生成必须明确参与计算的属性和版本。

不能将环境指纹视为绝对身份标识。

## 12. JDKDistribution 本体

### 12.1 定义

JDKDistribution 表示 Java 开发工具包的发行产品。

例如：

- Eclipse Temurin。
- Oracle JDK。
- Amazon Corretto。
- Azul Zulu。
- Microsoft Build of OpenJDK。
- BellSoft Liberica。
- OpenJDK 上游构建。

### 12.2 属性

| 属性 | 说明 |
|---|---|
| distributionId | 发行版标识 |
| vendor | 供应商 |
| distributionName | 发行版名称 |
| version | JDK 版本 |
| buildNumber | 构建编号 |
| releaseDate | 发布日期 |
| architecture | 目标架构 |
| javaSpecificationVersion | Java 规范版本 |
| javaHome | JAVA_HOME |
| source | 信息来源 |

### 12.3 版本语义

至少区分：

- Java Specification Version。
- JDK Feature Version。
- JDK Update Version。
- Build Number。
- Vendor Version。

不能仅用 `1.8`、`17` 或 `21` 表示完整运行环境版本。

## 13. JVMImplementation 本体

### 13.1 定义

JVMImplementation 表示 Java 虚拟机的具体实现。

例如：

- HotSpot。
- OpenJ9。
- GraalVM JVM。
- 其他兼容 JVM 实现。

### 13.2 属性

| 属性 | 说明 |
|---|---|
| implementationId | 实现标识 |
| implementationName | 实现名称 |
| vendor | 供应商 |
| version | JVM 版本 |
| build | 构建信息 |
| architecture | 运行架构 |
| supportedFeatures | 支持的特性 |
| source | 信息来源 |

### 13.3 JDK 与 JVM 的关系

JDK 是发行产品和工具集合，JVM 是运行时实现。

两者不能合并为一个概念。

不同 JDK 发行版可能使用相同或相近的 JVM 实现。

同一 JVM 实现也可能由不同供应商以不同发行版方式提供。

### 13.4 实现能力描述

平台应允许描述 JVM 实现支持的能力，例如：

- JFR。
- JMX。
- Attach API。
- JVMTI。
- GC 日志格式。
- Heap Dump。
- 特定诊断事件。

能力支持情况必须基于实际版本和运行配置判断，不能仅依据 JVM 名称推断。

## 14. RuntimeConfiguration 本体

### 14.1 定义

RuntimeConfiguration 表示 JVM 启动参数、系统属性和运行配置的结构化集合。

### 14.2 配置分类

| 分类 | 示例 |
|---|---|
| Heap Configuration | -Xms、-Xmx |
| GC Configuration | GC 选择和参数 |
| JIT Configuration | 编译器相关参数 |
| Thread Configuration | 线程栈大小 |
| Class Loading | 类加载相关参数 |
| JFR Configuration | JFR 录制配置 |
| Diagnostic Configuration | 诊断参数 |
| System Properties | -D 属性 |
| Environment Variables | 环境变量 |
| Native Configuration | Native Memory 相关参数 |

### 14.3 配置属性

| 属性 | 说明 |
|---|---|
| configurationId | 配置标识 |
| jvmInstanceId | 关联 JVM |
| configurationVersion | 配置版本 |
| capturedAt | 获取时间 |
| source | 配置来源 |
| startupArguments | 启动参数 |
| systemProperties | 系统属性 |
| environmentVariables | 环境变量 |
| runtimeFlags | 运行时 Flag |
| completeness | 完整性 |

### 14.4 配置安全

可能包含敏感信息的配置必须脱敏。

例如：

- 数据库密码。
- Token。
- 密钥。
- 认证凭据。
- 私有服务地址。

原始敏感值不得默认写入普通分析报告。

### 14.5 配置变化

如果运行时配置可以动态变化，必须记录：

- 变化前配置。
- 变化后配置。
- 变化时间。
- 变化来源。
- 是否为 JVM 动态变更。
- 是否经过用户授权。

启动参数与运行期间动态调整的参数应区分。

## 15. EnvironmentSnapshot 本体

### 15.1 定义

EnvironmentSnapshot 表示 JVM 在特定时间点或时间窗口内的运行环境状态快照。

### 15.2 快照内容

- JVM 版本。
- JDK 版本。
- 操作系统版本。
- CPU 架构。
- 主机资源。
- 容器资源限制。
- JVM 参数。
- 系统属性。
- JVM 可见处理器数量。
- JVM 内存参数。
- 已启用的诊断能力。
- 环境采集来源。

### 15.3 属性

| 属性 | 说明 |
|---|---|
| snapshotId | 快照标识 |
| jvmInstanceId | 目标 JVM |
| capturedAt | 快照时间 |
| timeRange | 适用时间范围 |
| snapshotType | 快照类型 |
| completeness | 完整性 |
| dataAssetId | 原始数据引用 |
| environmentId | 关联环境 |
| configurationId | 关联配置 |

### 15.4 快照类型

- STARTUP_SNAPSHOT
- PERIODIC_SNAPSHOT
- DIAGNOSTIC_SNAPSHOT
- PRE_ANALYSIS_SNAPSHOT
- POST_ANALYSIS_SNAPSHOT
- USER_IMPORTED_SNAPSHOT

### 15.5 快照不可变性

环境快照一旦生成，不应通过更新方式覆盖原始内容。

环境变化应产生新快照。

### 15.6 快照与性能数据关联

性能分析任务应尽可能引用与分析时间窗口匹配的环境快照。

如果没有完全匹配的快照，应标记环境信息的时间偏差和不确定性。

## 16. RuntimeIdentity 本体

### 16.1 定义

RuntimeIdentity 表示用于识别一次运行实例的身份信息集合。

它负责将平台生成的身份与 JVM、操作系统、容器和外部监控系统中的身份关联起来。

### 16.2 身份来源

| 来源 | 标识示例 |
|---|---|
| Platform | jvmInstanceId |
| Operating System | PID、Process Start Time |
| JVM | RuntimeMXBean Name |
| Container Runtime | Container ID |
| Kubernetes | Pod UID |
| Monitoring System | External Instance ID |
| OpenTelemetry | service.instance.id |

### 16.3 身份映射关系

一个 JVMInstance 可以具有多个外部身份标识。

一个外部标识可能因系统生命周期和命名空间变化而被重复使用。

因此身份映射必须包含：

- Namespace。
- Source Type。
- Source ID。
- Valid From。
- Valid Until。
- Confidence。
- Verification Status。

### 16.4 身份冲突

如果多个数据源对目标 JVM 的身份判断不一致，应创建身份冲突记录。

在身份冲突未解决前，不应自动合并相关数据。

## 17. RuntimeLifecycle 本体

### 17.1 定义

RuntimeLifecycle 表示 JVM 从启动、运行到退出的生命周期记录。

### 17.2 生命周期事件

- JVM_DISCOVERED。
- JVM_STARTED。
- JVM_READY。
- JVM_UNREACHABLE。
- JVM_RECOVERED。
- JVM_SHUTDOWN。
- JVM_CRASHED。
- JVM_RESTARTED。

### 17.3 生命周期属性

| 属性 | 说明 |
|---|---|
| lifecycleId | 生命周期记录标识 |
| jvmInstanceId | JVM 实例 |
| eventType | 生命周期事件类型 |
| occurredAt | 事件时间 |
| observedAt | 观测时间 |
| source | 事件来源 |
| reason | 原因 |
| confidence | 可信度 |

### 17.4 异常退出

不能将 JVM 失联直接认定为 JVM 崩溃。

只有存在退出状态、进程消失、系统事件或其他充分证据时，才能确认对应退出原因。

## 18. 领域关系与基数约束

### 18.1 核心关系表

| Domain | 关系 | Range | 基数 | 时间属性 |
|---|---|---|---|---|
| Application | hasDeployment | Deployment | 1:N | 是 |
| Deployment | containsUnit | DeploymentUnit | 1:N | 是 |
| DeploymentUnit | hostsRuntime | JVMInstance | 1:N | 是 |
| JVMInstance | associatedWith | Process | 1:1 | 是 |
| Process | runsOn | Host | N:1 | 是 |
| Process | runsIn | Container | N:0..1 | 是 |
| JVMInstance | usesEnvironment | RuntimeEnvironment | N:1 | 是 |
| RuntimeEnvironment | usesJDK | JDKDistribution | N:1 | 否 |
| RuntimeEnvironment | usesJVM | JVMImplementation | N:1 | 否 |
| JVMInstance | hasConfiguration | RuntimeConfiguration | 1:N | 是 |
| JVMInstance | hasSnapshot | EnvironmentSnapshot | 1:N | 是 |
| JVMInstance | hasIdentity | RuntimeIdentity | 1:N | 是 |
| JVMInstance | hasLifecycle | RuntimeLifecycle | 1:N | 是 |

### 18.2 基数解释

表中的基数以平台正常管理状态为基础。

实际部署可能存在以下情况：

- 应用尚未部署。
- JVM 尚未被发现。
- 容器信息不可获得。
- 主机信息不完整。
- 环境信息只能部分获取。

这些情况应使用缺失状态表达，不能伪造关联实体。

## 19. 身份关联与数据合并规则

### 19.1 自动关联

平台可根据以下信息进行自动关联：

- JVM RuntimeMXBean 信息。
- 进程启动时间。
- PID 和主机身份。
- 容器 ID。
- Kubernetes Pod UID。
- 外部监控实例标识。

### 19.2 自动关联约束

自动关联必须计算并保存匹配依据。

低置信度关联不能直接形成不可逆的数据合并。

### 19.3 多来源身份统一

建议采用以下流程：

```mermaid
flowchart TD
    A[接收外部 JVM 标识] --> B[解析身份来源]
    B --> C[查找已有 RuntimeIdentity]
    C --> D{存在匹配项?}
    D -->|否| E[创建候选 JVMInstance]
    D -->|是| F[比较生命周期与环境]
    F --> G{身份一致?}
    G -->|是| H[关联已有 JVMInstance]
    G -->|否| I[创建身份冲突记录]
    E --> J[记录匹配证据]
    H --> J
    I --> J
```

### 19.4 人工合并

人工确认合并时必须保留：

- 原始身份。
- 合并对象。
- 合并理由。
- 操作者。
- 操作时间。
- 合并前后的关联关系。

## 20. 典型场景

### 20.1 同一应用多 JVM 实例

```text
Application: order-service
  ├── DeploymentUnit: pod-A
  │     └── JVMInstance: jvm-001
  ├── DeploymentUnit: pod-B
  │     └── JVMInstance: jvm-002
  └── DeploymentUnit: pod-C
        └── JVMInstance: jvm-003
```

三个 JVMInstance 具有独立身份，但归属同一个 Application。

### 20.2 JVM 重启

```text
Process PID: 1200
  ├── JVMInstance: jvm-001
  │     └── TERMINATED
  └── JVMInstance: jvm-002
        └── RUNNING
```

如果 PID 发生复用，也不能把两个生命周期合并为同一个 JVMInstance。

### 20.3 容器重建

容器重建后，即使应用版本、镜像和配置不变，也应建立新的 Container 实例身份。

新的 JVMInstance 应关联新的容器实例。

### 20.4 JDK 升级

JDK 从 17 升级到 21 时：

- Application 身份不变。
- Deployment 可以创建新版本记录。
- 新 JVMInstance 使用新的 RuntimeEnvironment。
- JDKDistribution 发生变化。
- EnvironmentSnapshot 保留升级前后的环境信息。

### 20.5 离线文件导入

导入一份 JFR 文件时，如果能够识别目标 JVM：

- 关联已有 JVMInstance。
- 记录原始采集时间。
- 保留外部 RuntimeIdentity。
- 创建 DataAsset。

如果无法确定目标 JVM：

- 创建待确认的离线运行主体。
- 标记身份未知或部分已知。
- 不与已有 JVMInstance 强制合并。

## 21. 数据质量与安全约束

### 21.1 数据质量

环境属性必须支持以下状态：

- VERIFIED。
- OBSERVED。
- INFERRED。
- USER_PROVIDED。
- UNKNOWN。
- UNAVAILABLE。
- CONFLICTED。

### 21.2 敏感信息

以下数据需要按策略保护：

- 完整启动命令。
- 环境变量。
- JVM System Properties。
- 用户名和路径。
- 业务服务地址。
- 认证凭据。
- 容器环境配置。

### 21.3 最小采集原则

环境采集应优先使用只读接口。

不得为获取普通环境信息而默认启用高开销 Profiling、动态插桩或其他主动诊断能力。

### 21.4 数据保留

环境快照、身份映射和生命周期记录应支持独立保留策略。

历史数据删除不得破坏仍被分析结果引用的关键身份追溯关系。

## 22. 后续技术映射要求

### 22.1 Rust 类型映射

后续技术规范应考虑：

- JVMInstanceId Newtype。
- ProcessId Newtype。
- HostId Newtype。
- ContainerId Newtype。
- RuntimeIdentity。
- RuntimeEnvironment。
- RuntimeConfiguration。
- EnvironmentSnapshot。
- RuntimeLifecycleEvent。

不同身份标识不应直接共用普通 String 类型而失去语义约束。

### 22.2 SQLite 映射

建议持久化对象包括：

- applications
- deployments
- deployment_units
- jvm_instances
- processes
- hosts
- containers
- runtime_environments
- jdk_distributions
- jvm_implementations
- runtime_configurations
- environment_snapshots
- runtime_identities
- runtime_lifecycle_events

上述为逻辑对象建议，不代表最终物理表必须完全一一对应。

### 22.3 数据文件映射

环境快照和配置可以通过结构化数据文件保存完整内容。

SQLite 保存索引、身份、关系和元数据。

大规模历史指标、事件和 Profile 数据不应全部塞入普通关系表。

## 23. 领域一致性约束

1. JVMInstance 必须具有独立平台身份。
2. PID 不得作为 JVMInstance 唯一标识。
3. JVM 重启必须建立新的运行实例。
4. Process 身份必须考虑主机和生命周期。
5. Container 与 Pod 必须区分。
6. Application、Deployment、DeploymentUnit 必须区分。
7. JDKDistribution 与 JVMImplementation 必须区分。
8. JVM 启动配置与动态运行配置必须区分。
9. EnvironmentSnapshot 必须具有采集时间和来源。
10. 环境属性变化不得覆盖历史快照。
11. JVM 失联不得直接认定为进程退出。
12. 外部身份映射必须保留命名空间。
13. 低置信度身份关联不得自动执行不可逆合并。
14. 敏感运行参数必须执行脱敏和访问控制。
15. 离线分析对象不得伪装为当前在线 JVM。

## 24. 验收标准

| 编号 | 验收项 | 验收要求 |
|---|---|---|
| AC-001 | JVM 身份 | 支持独立 JVMInstance 身份 |
| AC-002 | PID 复用 | 能够识别 PID 复用造成的不同 JVM 生命周期 |
| AC-003 | 应用模型 | 区分 Application、Deployment 和 DeploymentUnit |
| AC-004 | 进程模型 | 支持进程生命周期身份 |
| AC-005 | 主机模型 | 支持物理机和虚拟机 |
| AC-006 | 容器模型 | 支持容器、Pod 和节点关联 |
| AC-007 | JDK 模型 | 支持多发行版和版本语义 |
| AC-008 | JVM 模型 | 支持多种 JVM 实现 |
| AC-009 | 配置模型 | 支持启动参数与动态配置 |
| AC-010 | 环境快照 | 支持历史环境快照 |
| AC-011 | 身份映射 | 支持多来源 RuntimeIdentity |
| AC-012 | 生命周期 | 支持 JVM 启动、失联、恢复和退出 |
| AC-013 | 数据质量 | 能够表达未知、推断和冲突 |
| AC-014 | 安全 | 敏感运行配置能够脱敏 |
| AC-015 | 离线支持 | 支持离线数据资产的目标身份关联 |

## 25. 与后续规范的关系

| 规范 | 继承和扩展内容 |
|---|---|
| JPA-02-001 | 顶层领域实体和关系基础 |
| JPA-02-003 | JVMInstance、RuntimeEnvironment |
| JPA-02-004 | JVMInstance、EnvironmentSnapshot |
| JPA-02-005 | JVMInstance、RuntimeLifecycle |
| JPA-02-006 | JVMInstance、Process |
| JPA-02-007 | JVMInstance、JVMImplementation |
| JPA-02-008 | Application、Deployment、JVMInstance |
| JPA-02-009 | JVMInstance、RuntimeEnvironment |
| JPA-02-010 | JVMInstance、DataAsset、AnalysisResult |
| JPA-02-011 | RuntimeLifecycle、EnvironmentSnapshot |
| JPA-02-012 | 所有运行主体与环境本体 |

---

**文档结束**