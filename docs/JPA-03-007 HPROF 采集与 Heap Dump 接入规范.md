# JPA-03-007 HPROF 采集与 Heap Dump 接入规范

- **规范编号**：JPA-03-007
- **规范名称**：HPROF 采集与 Heap Dump 接入规范
- **英文名称**：HPROF Collection and Heap Dump Integration Specification
- **版本**：V1.0
- **状态**：初稿
- **所属系列**：JPA-03 采集与集成架构
- **适用产品**：Java Performance Intelligence Platform
- **核心技术**：Rust + HPROF Parser + SQLite + File Storage
- **关联规范**：
  - JPA-01-004《内存分析业务规范》
  - JPA-02-001《JVM 性能分析领域本体规范》
  - JPA-02-003《CPU 与 Profile 本体规范》
  - JPA-02-004《内存与对象引用本体规范》
  - JPA-02-010《性能诊断与证据本体规范》
  - JPA-02-011《时间与关联语义规范》
  - JPA-02-012《统一性能数据模型规范》
  - JPA-03-001《JVM 数据采集总体规范》
  - JPA-03-004《Attach 与动态诊断规范》
  - JPA-03-005《JVMTI Agent 规范》
  - JPA-05-004《内存诊断规范》
  - JPA-05-007《生产环境安全控制规范》

---

## 1. 概述

### 1.1 建设目的

建立统一的 Java Heap Dump 获取、导入、解析和标准化机制，使平台能够分析 JVM 堆内存快照，并将分析数据交付统一内存分析引擎。

核心目标：

1. 支持 JVM 在线 Heap Dump 获取。
2. 支持离线 HPROF 文件导入。
3. 支持多种 HPROF 版本和记录类型。
4. 支持大型 Heap Dump 文件解析。
5. 支持对象实例及类元数据解析。
6. 支持对象引用关系重建。
7. 支持 GC Root 解析。
8. 支持对象图和支配树分析所需数据。
9. 支持对象大小和 Retained Size 分析所需数据。
10. 支持多个 Heap Dump 的比较分析。
11. 支持解析进度、资源预算和失败恢复。
12. 支持原始文件、解析数据和诊断结论之间的溯源。

### 1.2 产品能力定位

本规范负责 Heap Dump 数据接入与解析，不负责完整的内存诊断结论。

业务链路：

```mermaid
flowchart TD
    A[Heap Dump Source]
    B[Dump Acquisition]
    C[Raw HPROF Artifact]
    D[HPROF Validation]
    E[HPROF Parser]
    F[Object Model]
    G[Reference Graph]
    H[Memory Analysis Engine]
    I[Dominator Tree]
    J[Leak Candidate]
    K[Diagnostic Report]

    A --> B
    B --> C
    C --> D
    D --> E
    E --> F
    F --> G
    G --> H
    H --> I
    H --> J
    I --> K
    J --> K
```

### 1.3 技术原则

| 原则 | 说明 |
|---|---|
| 原始文件保留 | 不以解析结果替代原始 HPROF |
| 流式解析 | 避免一次性加载整个文件 |
| 大文件优先 | 面向数 GB 甚至更大的 Heap Dump 设计 |
| 引用完整性 | 对象引用不能因解析失败而静默丢失 |
| 身份明确 | 对象 ID 仅在对应 Dump 内有效 |
| 可重复解析 | 支持更换解析器版本重新分析 |
| 证据可追溯 | 结论能够回溯到对象、引用和原始记录 |
| 资源可控 | CPU、内存、磁盘和解析时间均可限制 |

---

## 2. Java Dump 产品能力边界

### 2.1 Dump 类型体系

产品建立统一 Dump 类型注册体系。

| Dump 类型 | 主要来源 | 分析规范 |
|---|---|---|
| Heap Dump | HPROF | JPA-03-007 |
| Thread Dump | jstack、jcmd | 后续线程 Dump 解析规范 |
| GC Log | JVM GC 日志 | JPA-03-008 |
| JFR Dump | JFR Recording | JPA-03-003 |
| JVM Crash Dump | hs_err 日志 | 后续 JVM Crash Dump 解析规范 |
| Core Dump | 操作系统 Core 文件 | 后续 Native Core 分析规范 |

### 2.2 Dump 分析统一入口

平台必须建立统一 Dump Analysis 模型。

```text
Dump Analysis
├── Dump Artifact
├── Dump Type
├── Source Metadata
├── Target JVM Metadata
├── Format Detection
├── Parser Selection
├── Parsing Task
├── Parsed Dataset
├── Analysis Task
├── Findings
├── Evidence
└── Diagnostic Report
```

### 2.3 HPROF 职责边界

HPROF Parser 负责：

- 文件格式识别。
- 文件头解析。
- Record 解析。
- 类信息解析。
- 对象实例解析。
- 对象引用提取。
- GC Root 记录解析。
- 原始对象 ID 管理。
- 数据完整性检查。

HPROF Parser 不负责：

- 判断内存泄漏。
- 自动判定根因。
- 生成最终支配树结论。
- 推断对象分配历史。
- 推断对象创建线程（除非其他独立数据源提供证据）。

---

## 3. HPROF 格式与解析要求

### 3.1 HPROF 定位

HPROF 是 JVM Heap Dump 常见的数据格式。

平台应以 HPROF 二进制格式为主要解析目标，支持标准记录以及 HotSpot 常见扩展记录。

不同 JDK 版本可能存在格式差异，不能只根据文件扩展名判断文件有效性。

### 3.2 文件结构

HPROF 文件通常由文件头和连续 Record 构成。

```text
HPROF File
├── Header
│   ├── Format Identifier
│   ├── Identifier Size
│   └── Timestamp
│
└── Records
    ├── UTF8 Records
    ├── Load Class Records
    ├── Stack Trace Records
    ├── Stack Frame Records
    ├── Heap Dump Records
    └── Other Records
```

### 3.3 文件头

必须解析：

- Format Identifier。
- Identifier Size。
- Timestamp。

Identifier Size 决定对象 ID 和相关标识符的字节宽度。

不得将所有 HPROF 对象 ID 固定为 32 位或 64 位。

### 3.4 Record 结构

常见 Record 包含：

- Tag。
- Time Delta。
- Record Length。
- Payload。

解析器必须：

1. 识别 Record Tag。
2. 校验 Record Length。
3. 限制读取范围。
4. 校验 Payload 长度。
5. 记录未知 Record。
6. 遇到不支持的结构时产生明确错误或降级状态。

### 3.5 Heap Dump 子记录

重点支持：

- ROOT_UNKNOWN。
- ROOT_JNI_GLOBAL。
- ROOT_JNI_LOCAL。
- ROOT_JAVA_FRAME。
- ROOT_NATIVE_STACK。
- ROOT_STICKY_CLASS。
- ROOT_THREAD_BLOCK。
- ROOT_MONITOR_USED。
- ROOT_THREAD_OBJECT。
- ROOT_INTERNED_STRING。
- ROOT_FINALIZING。
- ROOT_DEBUGGER。
- ROOT_REFERENCE_CLEANUP。
- ROOT_VM_INTERNAL。
- ROOT_JNI_MONITOR。
- CLASS_DUMP。
- INSTANCE_DUMP。
- OBJECT_ARRAY_DUMP。
- PRIMITIVE_ARRAY_DUMP。
- PRIMITIVE_ARRAY_NODATA。

不同格式版本的支持情况必须由 Parser Capability 声明。

### 3.6 扩展记录

对于 HotSpot 扩展记录和其他 JVM 实现扩展：

- 应建立独立扩展解析模块。
- 不得破坏标准 Record 解析。
- 未识别扩展必须保留原始记录位置。
- 不支持的记录不能被伪装成已解析数据。

---

## 4. Heap Dump 获取方式

### 4.1 在线获取

在线获取是指通过正在运行的 JVM 生成 Heap Dump。

可使用：

- JMX HotSpot Diagnostic MBean（在支持时）。
- Attach API。
- jcmd GC.heap_dump。
- 其他 JVM 提供的受支持诊断接口。

平台应将获取方式抽象为 Dump Acquisition Adapter。

### 4.2 离线导入

离线导入必须支持：

- 本地文件选择。
- 文件拖放。
- CLI 文件导入。
- Agent Skill 文件导入。
- 受控目录扫描。
- 批量导入。

### 4.3 在线获取流程

```mermaid
sequenceDiagram
    participant U as User
    participant C as Rust Core
    participant A as Acquisition Adapter
    participant J as JVM
    participant S as Artifact Store

    U->>C: Create Heap Dump Task
    C->>C: Validate Permission and Budget
    C->>A: Request Heap Dump
    A->>J: Execute Supported Diagnostic Operation
    J-->>A: Heap Dump File
    A->>S: Register Artifact
    S-->>C: Artifact Metadata
    C-->>U: Acquisition Result
```

### 4.4 获取风险

Heap Dump 生成可能导致：

- Stop-the-world 或明显运行时暂停。
- 磁盘 I/O 增加。
- 临时磁盘空间快速增长。
- 文件系统容量耗尽。
- 目标 JVM 响应时间恶化。

具体暂停行为取决于 JVM 实现、Dump 方式和运行环境。

### 4.5 生产环境授权

在线 Heap Dump 必须执行：

- 用户授权。
- 目标 JVM 身份确认。
- 磁盘空间预估。
- 文件大小预算。
- 采集时间预算。
- 操作审计。
- 敏感数据保护提示。

默认不应在生产环境自动执行大规模 Heap Dump。

---

## 5. Dump Artifact 管理

### 5.1 Artifact 模型

```text
DumpArtifact
├── Artifact ID
├── Dump Type
├── Original Filename
├── Storage Location
├── File Size
├── File Hash
├── Format Identifier
├── Identifier Size
├── Capture Timestamp
├── JVM Instance ID
├── Source Type
├── Acquisition Method
├── Acquisition Metadata
└── Artifact Status
```

### 5.2 来源分类

- ONLINE_CAPTURE。
- OFFLINE_IMPORT。
- AGENT_TRANSFER。
- EXTERNAL_TOOL。
- UNKNOWN_SOURCE。

### 5.3 原始文件保留

原始 HPROF 必须作为不可变 Artifact 保存。

解析器不能直接修改原始文件。

如需压缩、转换或切分，应生成新的派生 Artifact，并保留来源关系。

### 5.4 文件校验

至少支持：

- 文件大小检查。
- 文件头检查。
- SHA-256。
- 文件截断检查。
- Record 边界检查。
- 文件可读性检查。

### 5.5 文件安全

导入文件可能包含业务对象内容、字符串、凭据和其他敏感数据。

必须：

- 限制文件读取权限。
- 防止路径穿越。
- 防止恶意超大记录。
- 防止整数溢出。
- 限制解析资源。
- 避免将对象内容写入普通日志。
- 支持敏感 Artifact 的加密存储策略。

---

## 6. HPROF Parser 架构

### 6.1 总体结构

```text
hprof-parser
├── format
│   ├── header
│   ├── record
│   ├── identifier
│   └── tag
│
├── reader
│   ├── file-reader
│   ├── buffered-reader
│   └── random-access-reader
│
├── records
│   ├── utf8
│   ├── load-class
│   ├── stack-frame
│   ├── stack-trace
│   └── heap-dump
│
├── heap
│   ├── class-dump
│   ├── instance-dump
│   ├── object-array
│   ├── primitive-array
│   └── gc-root
│
├── index
│   ├── object-index
│   ├── class-index
│   ├── string-index
│   └── reference-index
│
├── validation
│   ├── format-validation
│   ├── reference-validation
│   └── integrity-validation
│
└── export
    ├── normalized-model
    └── analysis-dataset
```

### 6.2 解析模式

支持：

| 模式 | 说明 |
|---|---|
| Validation Only | 只验证文件结构 |
| Metadata Only | 只解析元数据 |
| Full Parse | 完整解析 |
| Lazy Parse | 按需读取部分对象数据 |
| Index Build | 构建对象和引用索引 |
| Incremental Resume | 从安全检查点恢复 |

### 6.3 流式解析

必须支持分块读取。

禁止：

- 将整个 HPROF 一次性读入内存。
- 为每条记录创建大量不必要的临时对象。
- 将全部对象引用长期保留在进程内存中。
- 在没有预算的情况下建立全量内存索引。

### 6.4 两阶段解析

推荐：

**第一阶段：结构解析与基础索引**

- 读取文件头。
- 解析 Record。
- 解析字符串和类元数据。
- 建立对象 ID 索引。
- 识别对象和数组记录。
- 记录 GC Root。

**第二阶段：引用关系构建**

- 解析对象字段引用。
- 解析对象数组引用。
- 建立反向引用索引。
- 检查引用完整性。
- 输出对象图数据集。

### 6.5 解析检查点

对于超大文件，支持安全检查点：

- 当前文件偏移。
- 已解析 Record 数。
- 当前解析阶段。
- 已完成索引分区。
- 数据集版本。
- 校验状态。

检查点不能使解析器跳过必要的完整性校验。

---

## 7. 对象与类数据解析

### 7.1 Class Dump

Class Dump 需要解析：

- Class Object ID。
- Stack Trace Serial。
- Super Class Object ID。
- Class Loader Object ID。
- Signers。
- Protection Domain。
- Instance Size。
- Constant Pool。
- Static Fields。
- Instance Fields。

### 7.2 类身份

类身份遵循 JPA-02-007。

必须考虑：

- 类名。
- ClassLoader。
- 类加载生命周期。
- 类定义版本。
- 类元数据来源。

不能只根据类名合并不同 ClassLoader 下的类。

### 7.3 Instance Dump

Instance Dump 应解析：

- Object ID。
- Class Object ID。
- Instance Data Length。
- Instance Field Data。

字段解析必须结合类定义及父类字段布局。

### 7.4 Object Array Dump

对象数组必须支持：

- Array Object ID。
- Array Length。
- Element Object IDs。
- Element Type。

数组元素引用必须进入对象引用模型。

### 7.5 Primitive Array Dump

基本类型数组需要支持：

- Byte。
- Char。
- Short。
- Int。
- Long。
- Float。
- Double。
- Boolean。

数组元素数据可以按需解析，避免大型数组造成内存峰值。

### 7.6 对象大小

必须区分：

- Shallow Size。
- Retained Size。
- Array Size。
- Estimated Size。

HPROF 中记录的实例大小或相关对象大小信息，不能直接等同于所有场景下完整的 JVM 对象实际占用。

必要时应结合目标 JVM 的对象布局和压缩指针配置。

---

## 8. 对象引用关系重建

### 8.1 引用类型

至少支持：

- Instance Field Reference。
- Static Field Reference。
- Object Array Reference。
- Class Metadata Reference。
- GC Root Reference。

### 8.2 引用关系模型

```text
ObjectReference
├── Source Object ID
├── Target Object ID
├── Reference Type
├── Field Name
├── Field Descriptor
├── Array Index
├── Source Class ID
└── Reference Provenance
```

### 8.3 正向引用

正向引用表示：

```text
Object A ──references──> Object B
```

需要保留：

- 源对象。
- 目标对象。
- 引用字段。
- 引用类型。

### 8.4 反向引用

反向引用用于查询：

- 哪些对象引用当前对象。
- 哪些引用链保持对象存活。
- 对象的上游持有者。
- GC Root 到对象的路径。

反向引用索引应支持分区构建。

### 8.5 引用完整性

必须检测：

- 未知目标对象。
- 重复对象 ID。
- 引用字段缺失。
- 不一致的数组长度。
- 类定义缺失。
- 不支持的引用结构。

引用不完整时必须将对象图标记为 PARTIAL。

---

## 9. GC Root 解析

### 9.1 GC Root 定位

GC Root 是对象存活分析的重要起点。

常见类型包括：

- JNI Global。
- JNI Local。
- Java Stack。
- Native Stack。
- System Class。
- Thread Object。
- Monitor Used。
- Interned String。
- Debugger。
- VM Internal。
- JNI Monitor。

具体根类型及语义需要结合 HPROF 记录类型和 JVM 实现解释。

### 9.2 GC Root 模型

```text
GcRoot
├── Root ID
├── Root Type
├── Object ID
├── Thread Serial
├── Stack Trace Serial
├── Reference Context
└── Source Record
```

### 9.3 GC Root 到对象路径

平台应支持分析：

- Root Object。
- Direct Reference。
- Reference Chain。
- Reachable Object。
- Retained Object。

### 9.4 Root 语义限制

GC Root 表示 JVM 堆快照中的可达性根，不等于业务意义上的所有权关系。

某对象被 Root 引用，不代表业务代码一定需要保留该对象。

需要结合引用链和业务上下文解释。

---

## 10. 对象图与支配树数据准备

### 10.1 对象图

对象图是 Heap Dump 分析的核心结构。

```text
Heap Graph
├── Object Nodes
├── Class Nodes
├── Reference Edges
├── GC Root Nodes
└── Reachability Metadata
```

### 10.2 图构建

解析器应提供：

- 对象节点。
- 类节点。
- 引用边。
- GC Root。
- 对象大小。
- 对象类型。
- 可达性状态。

### 10.3 Dominator Tree

Dominator Tree 不是 HPROF 文件中的直接记录，而是根据对象图和 GC Root 可达性计算得到的分析结构。

解析器负责提供完整图数据。

JPA-04-005《支配树与引用链分析规范》负责：

- 支配关系计算。
- Immediate Dominator。
- Dominator Tree。
- Retained Size。
- 引用路径分析。

### 10.4 Retained Size

Retained Size 必须按照支配关系计算。

不能将一个对象直接引用的所有对象大小简单相加后称为 Retained Size。

多个对象可能共享被引用对象，必须避免重复计算。

---

## 11. 大型 Heap Dump 处理

### 11.1 规模要求

平台应将数 GB 级 HPROF 作为重要设计目标。

实际支持上限由运行环境、磁盘空间、解析模式和资源预算共同决定。

### 11.2 内存管理

建议采用：

- 分块读取。
- 对象 ID 索引分区。
- 磁盘索引。
- 外部排序。
- 分区引用关系构建。
- 按需对象加载。
- 有界缓存。

### 11.3 存储技术

V1.0：

- SQLite：任务、元数据、索引目录。
- 文件存储：原始 HPROF。
- 分区二进制文件：对象与引用数据。
- Arrow / Parquet：适合列式分析的标准化数据集。

不得将所有对象和引用关系直接存入单一 SQLite 数据库而不评估写入性能和存储膨胀。

### 11.4 分区策略

可按对象 ID 或内部索引范围进行分区。

每个分区应具备：

- 分区编号。
- 对象范围。
- 记录数量。
- 文件位置。
- 校验信息。
- 解析状态。

### 11.5 资源控制

解析任务必须具备：

- 最大内存使用。
- 最大 CPU 使用。
- 最大磁盘占用。
- 最大解析时长。
- 最大对象数量。
- 最大引用数量。
- 最大单记录长度。

超过预算时应暂停、取消或进入受控降级。

---

## 12. Heap Dump 比较分析数据准备

### 12.1 比较目标

支持多个 Dump 的数据比较，为内存增长和泄漏候选分析提供证据。

### 12.2 比较维度

- 类实例数量变化。
- 对象数量变化。
- 类占用空间变化。
- 数组数量变化。
- GC Root 分布变化。
- Retained Size 变化。
- 引用关系变化。
- ClassLoader 分布变化。

### 12.3 对象身份问题

不同 Heap Dump 中的 Object ID 不能直接比较。

对象 ID 只在对应 Dump 内有效。

跨 Dump 对象匹配必须采用独立匹配策略，结合：

- 对象类型。
- 对象字段特征。
- 引用结构。
- 业务标识（如果可安全获取）。
- 类加载器。
- 对象内容摘要。

匹配结果必须带置信度。

### 12.4 泄漏候选

两个 Dump 中同类对象数量增加，只能说明对象数量变化。

不能直接证明内存泄漏。

必须结合：

- 多时间点快照。
- GC 后存活情况。
- 对象生命周期。
- 引用链变化。
- 业务负载变化。
- Retained Size。
- 类加载器生命周期。

---

## 13. 解析质量与错误处理

### 13.1 解析状态

- CREATED。
- VALIDATING。
- PARSING。
- INDEXING。
- BUILDING_REFERENCES。
- COMPLETED。
- PARTIAL。
- FAILED。
- CANCELLED。

### 13.2 错误分类

- INVALID_HEADER。
- UNSUPPORTED_FORMAT。
- INVALID_IDENTIFIER_SIZE。
- INVALID_RECORD_LENGTH。
- TRUNCATED_RECORD。
- DUPLICATE_OBJECT_ID。
- UNKNOWN_REFERENCE。
- CLASS_METADATA_MISSING。
- UNSUPPORTED_HEAP_RECORD。
- RESOURCE_LIMIT_EXCEEDED。
- STORAGE_FAILURE。

### 13.3 部分解析

如果某些扩展记录无法解析，但核心对象数据完整，可以允许 PARTIAL 状态。

如果关键 Heap Dump Record 截断或对象引用关系严重不完整，则必须阻止产生误导性的完整性结论。

### 13.4 质量指标

必须记录：

- Total Record Count。
- Parsed Record Count。
- Unsupported Record Count。
- Object Count。
- Reference Count。
- GC Root Count。
- Invalid Reference Count。
- Truncated Record Count。
- Missing Class Metadata Count。
- Parse Duration。
- Peak Memory Usage。

---

## 14. 统一 Dump 分析架构

### 14.1 Dump Registry

产品应建立统一 Dump 类型注册表：

```text
Dump Registry
├── HPROF Parser
├── Thread Dump Parser
├── GC Log Parser
├── JFR Parser
├── JVM Crash Log Parser
└── Core Dump Adapter
```

各 Parser 通过统一接口注册。

### 14.2 统一解析接口

建议定义：

```rust
pub trait DumpParser: Send + Sync {
    fn descriptor(&self) -> DumpParserDescriptor;

    async fn detect(
        &self,
        artifact: &DumpArtifact,
    ) -> Result<DumpFormatDetection>;

    async fn validate(
        &self,
        artifact: &DumpArtifact,
    ) -> Result<DumpValidationResult>;

    async fn parse(
        &self,
        request: &DumpParseRequest,
    ) -> Result<DumpParseResult>;

    async fn inspect(
        &self,
        request: &DumpInspectRequest,
    ) -> Result<DumpInspectionResult>;
}
```

该接口为架构建议，实际实现需根据文件访问、流式解析和任务取消机制细化。

### 14.3 Dump Parser 与 Analysis Engine

```mermaid
flowchart TB
    A[Dump Artifact]
    B[Dump Type Detection]
    C[Parser Registry]
    D1[HPROF Parser]
    D2[Thread Dump Parser]
    D3[GC Log Parser]
    D4[JFR Parser]
    D5[Crash Log Parser]
    E[Unified Data Model]
    F[Analysis Engine]
    G[Diagnostic Findings]
    H[Evidence]
    I[Report]

    A --> B
    B --> C
    C --> D1
    C --> D2
    C --> D3
    C --> D4
    C --> D5
    D1 --> E
    D2 --> E
    D3 --> E
    D4 --> E
    D5 --> E
    E --> F
    F --> G
    G --> H
    H --> I
```

### 14.4 统一分析工作台

Dump 分析入口应支持：

- 自动识别文件类型。
- 自动选择解析器。
- 文件格式验证。
- 解析进度。
- 解析质量。
- 分析结果导航。
- 原始文件定位。
- 诊断证据追溯。
- 多 Dump 比较。

---

## 15. Rust 技术实现

### 15.1 模块规划

```text
jpa-dump
├── dump-api
├── dump-registry
├── dump-artifact
├── dump-detection
├── dump-validation
├── dump-parser
├── dump-task
├── dump-normalizer
├── dump-storage
└── dump-quality

jpa-hprof
├── hprof-format
├── hprof-reader
├── hprof-record
├── hprof-heap
├── hprof-object
├── hprof-class
├── hprof-reference
├── hprof-gc-root
├── hprof-index
├── hprof-validation
└── hprof-export
```

### 15.2 内存模型

对象数量巨大时，应避免将所有对象直接映射为大量独立 Rust Heap Allocation。

建议使用：

- 紧凑结构体。
- 整数索引。
- 连续数据块。
- 内存映射（按平台和访问模式评估）。
- 分区数据文件。
- 有界缓存。

### 15.3 ID 表示

对象 ID 应采用与文件 Identifier Size 对应的整数表示，并在内部统一转换为足够宽的无符号整数类型。

必须保留原始对象 ID。

不能将对象 ID 当作 SQLite 自动递增主键直接替换后丢失原始身份。

### 15.4 解析器安全

- 所有长度字段必须校验。
- 禁止整数溢出。
- 禁止越界读取。
- 限制嵌套和数组规模。
- 不信任文件中的字符串。
- 不执行 Dump 中包含的任何代码。
- 对异常记录进行隔离。
- 使用模糊测试验证二进制解析边界。

---

## 16. SQLite 与文件存储模型

### 16.1 建议表

| 表名 | 用途 |
|---|---|
| dump_artifact | Dump 文件元数据 |
| dump_format | 文件格式信息 |
| dump_parse_task | 解析任务 |
| dump_parse_result | 解析结果 |
| dump_parse_quality | 解析质量 |
| dump_parser_registry | 解析器注册 |
| hprof_class | 类元数据 |
| hprof_object_partition | 对象分区 |
| hprof_reference_partition | 引用分区 |
| hprof_gc_root | GC Root 索引 |
| hprof_index_manifest | 索引清单 |

### 16.2 大型对象数据

对象和引用数据不建议默认全部逐行写入 SQLite。

建议采用分层存储：

- SQLite：任务和元数据。
- 二进制分区：对象和引用。
- Arrow / Parquet：列式查询数据。
- 文件系统：原始 HPROF。

### 16.3 数据集版本

每个解析结果必须记录：

- Parser Version。
- Schema Version。
- Source Artifact Hash。
- Parse Configuration。
- Build Timestamp。
- Quality Status。

更换解析器版本后，可以从原始 HPROF 重新构建数据集。

---

## 17. 测试与验收

### 17.1 格式测试

- 不同 Identifier Size。
- 标准 Record。
- Heap Dump Record。
- HotSpot 扩展 Record。
- 未知 Record。
- 截断文件。
- 非法长度。
- 损坏文件。

### 17.2 对象解析测试

- 普通对象。
- 继承对象。
- 静态字段。
- 基本类型数组。
- 对象数组。
- 多 ClassLoader。
- 重复类名。
- 大型对象数组。

### 17.3 引用关系测试

- 单层引用。
- 多层引用。
- 循环引用。
- 共享引用。
- 不可达对象。
- 多 GC Root。
- JNI 引用。
- 数组引用。

### 17.4 大文件测试

至少覆盖：

- 数百 MB。
- 1 GB 级。
- 多 GB。
- 高对象数量。
- 高引用密度。
- 大型数组。
- 高 Class 数量。

测试重点包括：

- 峰值内存。
- 解析吞吐量。
- 磁盘读写。
- 索引构建时间。
- 取消响应时间。
- 检查点恢复能力。

### 17.5 正确性测试

必须验证：

1. 对象数量与已知基准一致。
2. 类元数据解析正确。
3. 对象字段布局正确。
4. 对象引用关系正确。
5. GC Root 记录正确。
6. 数组元素解析正确。
7. 不同 Identifier Size 处理正确。
8. 部分解析状态能够准确反映缺失数据。

### 17.6 验收标准

1. 支持 HPROF 文件导入。
2. 支持在线 Heap Dump 获取。
3. 支持文件格式自动识别。
4. 支持 Record 级解析。
5. 支持 Class Dump。
6. 支持 Instance Dump。
7. 支持对象数组和基本类型数组。
8. 支持 GC Root 解析。
9. 支持对象引用关系重建。
10. 支持大型文件流式解析。
11. 支持解析任务取消。
12. 支持解析质量报告。
13. 支持原始文件保留。
14. 支持统一 Dump Artifact 管理。
15. 支持解析器版本化。
16. 不将单次 Heap Dump 直接判定为内存泄漏。
17. 不将 HPROF 解析能力等同完整 Java Dump 分析能力。

---

## 18. 版本演进

### V1.0

- HPROF 文件导入。
- HPROF 文件头解析。
- Record 解析。
- 对象和类元数据。
- 对象数组。
- GC Root。
- 对象引用关系。
- 基础对象索引。
- 大文件分块解析。
- 统一 Dump Artifact 模型。

### V1.1

- 完整引用索引优化。
- 大型 Heap Dump 磁盘索引。
- 增量解析恢复。
- 多 Dump 比较。
- 更丰富的 HotSpot 扩展支持。

### V1.2

- 更高性能对象图构建。
- 超大规模引用图处理。
- 多种 JVM 实现格式适配。
- 内存布局估算增强。

### V2.0

- 跨时间对象匹配。
- 多快照对象生命周期分析。
- Heap Dump 与 GC Log、JFR 联合分析。
- 高级内存泄漏证据分析。

---

## 19. 规范总结

本规范确定以下技术决策：

1. HPROF 是平台 Heap Dump 分析的核心输入格式。
2. 在线 Heap Dump 和离线 HPROF 导入共享统一 Artifact 模型。
3. HPROF Parser 采用独立解析器架构。
4. 解析过程采用流式读取和分区索引。
5. 对象、类、引用和 GC Root 必须统一建模。
6. 原始 HPROF 必须保留。
7. 支配树和 Retained Size 由分析引擎计算。
8. 多个 Heap Dump 之间不能直接比较原始 Object ID。
9. Heap Dump 不能单独证明内存泄漏。
10. 产品必须建立统一 Dump Registry 和 Dump Analysis 入口。
11. Thread Dump、GC Log、JFR、JVM Crash Log 和 Core Dump 必须由独立解析模块负责。
12. Dump 分析结果必须能够回溯到原始文件和具体证据。

**本规范确立了 Heap Dump 解析能力，并为产品进一步建设完整 Java Dump 离线分析体系提供统一接入基础。**