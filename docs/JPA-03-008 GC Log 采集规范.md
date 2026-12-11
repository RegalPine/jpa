# JPA-03-008 GC Log 采集规范

| 文档属性 | 内容 |
|---|---|
| 文档编号 | JPA-03-008 |
| 文档名称 | GC Log 采集规范 |
| 所属系列 | Java Performance Intelligence Architecture（JPA） |
| 所属架构域 | JPA-03 采集与集成架构 |
| 版本 | V1.0 |
| 状态 | 初稿 |
| 技术实现语言 | Rust |
| 适用范围 | Java 8 及以上 HotSpot JVM，优先支持 Java 8、11、17、21、25 |
| 上游规范 | JPA-03-001《JVM 数据采集总体规范》 |
| 关联规范 | JPA-01-005《GC 分析业务规范》、JPA-02-005《GC 事件本体规范》、JPA-02-011《时间与关联语义规范》、JPA-02-012《统一性能数据模型规范》 |
| 下游规范 | JPA-04-006《GC 分析引擎规范》 |

---

## 1. 概述

### 1.1 建设背景

GC Log 是 JVM 垃圾回收活动的重要观测数据源，记录垃圾回收事件、暂停时间、堆内存变化、内存区域使用情况以及部分 JVM 内部运行活动。

通过 GC Log，可以分析：

- 垃圾回收发生频率。
- Young GC、Mixed GC、Full GC 等回收事件。
- GC Pause 和应用暂停时间。
- 回收前后的堆内存变化。
- 各内存区域的使用情况。
- 对象晋升和老年代增长趋势。
- Concurrent GC 阶段及其持续时间。
- GC 失败、晋升失败、分配失败等异常。
- GC 活动与应用吞吐量、请求延迟之间的关联线索。

不同 Java 版本、垃圾收集器和 JVM 参数产生的日志格式存在明显差异。尤其是 Java 9 引入统一日志系统后，GC 日志的输出形式与 Java 8 传统 GC 日志存在较大差异。

因此，产品需要建立独立的 GC Log 采集与解析体系。

### 1.2 建设目标

本规范定义：

1. GC Log 数据源接入方式。
2. 不同 Java 版本的 GC Log 格式支持。
3. GC Log 文件发现、读取、轮转和增量采集。
4. GC Log 解析器架构。
5. GC 事件标准化模型。
6. GC 日志时间语义与 JVM 实例关联。
7. GC Log 数据质量和异常处理。
8. GC Log 与其他性能数据源的关联方式。
9. 大型日志文件的资源控制。
10. GC Log 采集器与后续分析引擎的接口。

### 1.3 设计原则

| 原则 | 要求 |
|---|---|
| 多版本兼容 | 支持 Java 8 传统格式及 Java 9+ 统一日志格式 |
| 多收集器兼容 | 不将解析逻辑绑定到单一垃圾收集器 |
| 解析与分析分离 | 解析器不直接输出根因结论 |
| 原始数据保留 | 保留原始日志及原始记录位置 |
| 事件标准化 | 不同格式转换为统一 GC 事件模型 |
| 增量处理 | 支持持续追加和日志轮转 |
| 可恢复处理 | 支持解析检查点和断点续传 |
| 低资源消耗 | 不因解析大型日志影响目标 JVM |
| 证据可追溯 | 所有标准化事件可追溯到原始日志 |
| 不确定性显式化 | 缺失、推断和估算字段必须标记质量状态 |

---

## 2. GC Log 数据源范围

### 2.1 数据源分类

GC Log 采集体系支持以下数据来源。

| 数据源 | 说明 | 支持方式 |
|---|---|---|
| JVM GC Log 文件 | JVM 输出的垃圾回收日志 | 文件读取、Tail |
| Unified Logging | Java 9+ 统一日志系统 | 文件读取、Tail |
| Legacy GC Logging | Java 8 及以前传统 GC 日志 | 文件读取、Tail |
| GC 日志压缩文件 | 历史轮转日志 | 离线解压解析 |
| 标准输出日志 | JVM 将 GC 日志输出到 stdout/stderr | 外部日志文件接入 |
| 外部日志平台 | 集中式日志系统导出的 GC 日志 | 文件导入或标准化适配器 |
| 历史归档 | 生产环境保存的历史 GC 日志 | 离线批量解析 |

### 2.2 Java 版本与日志机制

#### 2.2.1 Java 8 传统 GC Logging

Java 8 常见 GC 日志参数包括：

```bash
-XX:+PrintGC
-XX:+PrintGCDetails
-XX:+PrintGCTimeStamps
-XX:+PrintGCDateStamps
-XX:+PrintHeapAtGC
-Xloggc:/var/log/java/gc.log
```

常见日志特征：

- 使用传统 GC 日志输出格式。
- 日志选项通过独立 JVM 参数配置。
- GC 类型和内存区域信息以文本形式输出。
- 部分事件由多行记录组成。
- 不同收集器输出内容差异较大。

#### 2.2.2 Java 9+ Unified Logging

Java 9 起引入 Unified Logging。

典型配置：

```bash
-Xlog:gc*:file=/var/log/java/gc.log:time,uptime,level,tags
```

也可以指定更详细的日志选择器：

```bash
-Xlog:gc*=debug:file=/var/log/java/gc.log:time,uptime,level,tags
```

Unified Logging 具有以下特征：

- 统一日志输出框架。
- 支持日志标签组合。
- 支持日志级别。
- 支持时间戳和 JVM 运行时间。
- 支持文件轮转。
- 不同 GC 事件具有不同标签和详细程度。

解析器必须理解 Unified Logging 的外层日志头部和 GC 事件内容，但不得将某一种固定输出模板视为所有 JVM 版本的通用格式。

### 2.3 支持的垃圾收集器

解析器应支持识别以下垃圾收集器及其常见日志形式：

| 垃圾收集器 | 主要分析对象 |
|---|---|
| Serial GC | Young GC、Full GC |
| Parallel GC | Parallel Scavenge、Parallel Old |
| CMS | Initial Mark、Concurrent Mark、Remark、Concurrent Sweep |
| G1 GC | Young、Mixed、Concurrent Cycle、Remark、Cleanup、Full GC |
| ZGC | Concurrent GC Cycle、Pause Mark Start、Pause Mark End 等阶段 |
| Shenandoah | Concurrent Cycle、Degenerated GC、Full GC |
| Epsilon GC | 不回收行为及分配相关信息 |

解析器应将收集器识别与事件类型识别分开。

某些 JVM 版本可能改变同一收集器的日志标签或文本表达，不能仅依靠单一字符串判断收集器类型。

### 2.4 数据源能力声明

每个 GC Log Parser 必须声明能力。

```text
ParserCapability
├── JavaVersionRange
├── LogFormat
├── CollectorTypes
├── SupportedEventTypes
├── TimestampCapabilities
├── HeapRegionCapabilities
├── PauseDurationCapabilities
├── ConcurrentPhaseCapabilities
├── RotationCapabilities
└── CompressionCapabilities
```

能力声明至少包括：

- 支持的 Java 主版本。
- 支持的日志格式。
- 支持的垃圾收集器。
- 支持的事件类型。
- 是否支持多行事件。
- 是否支持精确暂停时间提取。
- 是否支持堆区域解析。
- 是否支持并发阶段解析。
- 是否支持时间戳转换。
- 是否支持日志轮转恢复。

---

## 3. GC Log 采集架构

### 3.1 总体架构

```mermaid
flowchart TB
    A[GC Log Source] --> B[Source Discovery]
    B --> C[Source Adapter]
    C --> D[Raw Log Reader]
    D --> E[Rotation Manager]
    E --> F[Raw Record Buffer]
    F --> G[Format Detection]
    G --> H[Parser Registry]
    H --> I[GC Log Parser]
    I --> J[Event Normalizer]
    J --> K[Timestamp Resolver]
    K --> L[Quality Validator]
    L --> M[Unified GC Event]
    M --> N[Ingestion Pipeline]
    N --> O[Data Storage]
    N --> P[Analysis Engine]
```

### 3.2 架构分层

| 层级 | 职责 |
|---|---|
| Source Discovery | 发现 GC Log 文件和日志流 |
| Source Adapter | 适配文件、压缩文件和外部日志源 |
| Raw Log Reader | 读取原始日志 |
| Rotation Manager | 识别日志轮转及文件变化 |
| Raw Record Buffer | 管理原始记录缓冲 |
| Format Detection | 识别日志格式和版本 |
| Parser Registry | 管理解析器 |
| GC Log Parser | 解析原始日志 |
| Event Normalizer | 标准化 GC 事件 |
| Timestamp Resolver | 解析和校正时间信息 |
| Quality Validator | 验证解析结果 |
| Ingestion Pipeline | 写入统一数据模型 |
| Data Storage | 保存原始数据和标准化数据 |

### 3.3 采集模式

定义以下采集模式：

| 模式 | 说明 |
|---|---|
| Static Import | 导入已有 GC Log 文件 |
| Directory Import | 导入目录下的日志文件 |
| Incremental Tail | 监控日志追加 |
| Rotation Following | 跟踪轮转后的新文件 |
| Archive Import | 导入压缩归档日志 |
| Stream Import | 从外部日志流导入 |

### 3.4 采集与解析分离

GC Log 采集与解析必须解耦。

采集层负责：

- 获取数据。
- 维护文件读取位置。
- 管理轮转。
- 保存原始记录。
- 生成采集元数据。

解析层负责：

- 识别格式。
- 解析日志结构。
- 生成事件。
- 标记解析质量。
- 维护解析检查点。

采集失败不能直接导致已保存原始数据丢失。

---

## 4. GC Log 文件发现与接入

### 4.1 文件发现

支持以下方式：

1. 用户手动选择文件。
2. 用户选择目录进行批量导入。
3. 配置 JVM 日志路径后自动发现。
4. 在线诊断任务发现目标 JVM 的 GC 日志路径。
5. 外部日志平台提供文件或数据流。

文件发现不得默认扫描整个文件系统。

### 4.2 JVM GC Log 路径发现

可以通过以下信息辅助发现：

- JVM 启动参数。
- `-Xloggc` 参数。
- Unified Logging 参数。
- JVM 参数配置。
- 用户指定的日志目录。
- 外部部署配置。

需要注意：

JVM 启动参数可能包含敏感信息，采集器应只提取与 GC 日志路径有关的配置，不应无必要地保存全部参数内容。

### 4.3 文件接入元数据

每个文件必须记录：

| 字段 | 说明 |
|---|---|
| source_id | 数据源标识 |
| artifact_id | 原始文件标识 |
| file_name | 文件名称 |
| file_path | 文件路径或逻辑路径 |
| file_size | 文件大小 |
| modified_at | 最后修改时间 |
| discovered_at | 发现时间 |
| file_format | 文件格式 |
| compression_type | 压缩类型 |
| encoding | 字符编码 |
| content_hash | 文件内容摘要 |
| source_type | 数据源类型 |
| associated_jvm_id | 关联 JVM 实例 |
| collection_mode | 采集模式 |

文件路径属于环境信息，应遵循敏感信息保护策略。

### 4.4 文件编码

默认支持：

- UTF-8。
- ASCII 兼容文本。

其他编码应允许通过显式配置指定。

不得在编码识别失败时静默丢弃字符。

无法解析的字节序列应保留原始内容，并产生编码质量告警。

---

## 5. 日志轮转与增量读取

### 5.1 轮转类型

必须考虑：

- JVM 自身轮转。
- 文件重命名轮转。
- 新文件创建。
- 文件截断后重新写入。
- 文件删除。
- 外部日志系统归档。
- 压缩归档。
- 多个日志文件并行存在。

### 5.2 文件身份

不能仅以文件名作为文件唯一身份。

建议使用：

```text
LogFileIdentity
├── SourceId
├── FileSystemIdentity
├── FileName
├── CreationMetadata
├── InitialContentFingerprint
└── RotationSequence
```

文件系统身份信息应按操作系统能力获取。

在无法取得稳定文件身份的环境中，使用路径、文件元数据和内容指纹组合判断，并标记身份判断置信度。

### 5.3 增量读取检查点

每个文件必须维护读取检查点：

```text
ReadCheckpoint
├── ArtifactId
├── FileIdentity
├── ByteOffset
├── LastCompleteRecordOffset
├── LastRecordFingerprint
├── FileSizeAtCheckpoint
├── LastModifiedAtCheckpoint
└── CheckpointVersion
```

`ByteOffset` 表示读取位置。

`LastCompleteRecordOffset` 表示最后一个完整日志记录的结束位置。

对于多行 GC 事件，不允许将未完整的事件错误地提交为完整事件。

### 5.4 文件截断处理

如果检测到：

```text
CurrentFileSize < PreviousFileSize
```

应检查文件是否发生截断或替换。

处理要求：

1. 识别文件身份是否变化。
2. 判断是否属于轮转。
3. 保留历史文件读取状态。
4. 为新文件建立新的检查点。
5. 防止同一批日志重复入库。
6. 不因文件截断而覆盖已有原始数据。

### 5.5 文件轮转期间的处理

轮转可能导致：

- 旧文件继续被读取。
- 新文件已创建但尚无内容。
- 新旧文件同时存在。
- 文件被压缩。
- 文件被删除。

采集器必须允许短时间存在多个活跃读取对象。

对于被删除但仍可通过已打开文件句柄读取的文件，应根据平台行为决定是否继续读取。

无法继续读取时，生成采集完整性告警。

### 5.6 重复数据识别

增量读取必须支持幂等处理。

建议生成：

```text
RecordIdentity =
Hash(
    ArtifactIdentity,
    RecordStartOffset,
    RecordEndOffset,
    RawRecordFingerprint
)
```

幂等键用于避免轮转恢复、任务重试和检查点回退造成重复事件。

---

## 6. GC Log 格式识别

### 6.1 格式类型

定义：

```text
GcLogFormat
├── LegacyJava8
├── UnifiedLogging
├── ExternalNormalized
└── Unknown
```

`Unknown` 表示无法可靠识别的格式。

不得通过猜测强行选择解析器。

### 6.2 格式检测依据

格式检测可以参考：

- 日志头部。
- 时间戳结构。
- Unified Logging 标签。
- 日志级别。
- 事件关键字。
- Java 版本元数据。
- 用户提供的 JVM 配置。
- 已知收集器特征。

格式识别结果应包含：

```text
FormatDetectionResult
├── DetectedFormat
├── JavaVersion
├── CollectorType
├── Confidence
├── DetectionEvidence
└── Warnings
```

如果仅凭文本推断 Java 版本或收集器类型，必须标记为推断值。

### 6.3 解析器选择

Parser Registry 应根据：

- 格式类型。
- Java 版本。
- 收集器类型。
- 日志能力。
- 解析器版本。

选择合适的解析器。

解析器必须允许局部能力缺失，而不是因为某些可选字段无法解析就拒绝整份日志。

---

## 7. 原始日志记录模型

### 7.1 Raw Log Record

定义统一原始记录：

```text
RawLogRecord
├── RecordId
├── ArtifactId
├── StartOffset
├── EndOffset
├── RawText
├── RawBytesReference
├── FirstSeenAt
├── RecordType
├── Completeness
└── SourceMetadata
```

其中：

- `RawText`：解码后的日志文本。
- `RawBytesReference`：原始字节数据的引用。
- `StartOffset`：记录起始字节位置。
- `EndOffset`：记录结束字节位置。
- `Completeness`：完整性状态。

原始记录应支持多行内容。

### 7.2 记录完整性

```text
RecordCompleteness
├── Complete
├── Pending
├── Truncated
├── Corrupted
└── Unknown
```

解析器不得把 `Pending` 状态记录提交为最终事件。

### 7.3 多行事件

部分 GC Log 事件包含多个连续日志行。

例如：

- GC 事件摘要。
- 堆区域明细。
- GC 前后内存信息。
- Concurrent GC 阶段。
- 详细 GC Cause。
- JVM 内部事件附加信息。

解析器应具有事件组装能力。

事件组装需要使用：

- 时间戳。
- 事件开始标识。
- GC ID（如果存在）。
- 标签。
- 事件上下文。
- 收集器特定结构。

不得仅通过相邻行合并来认定事件归属。

---

## 8. GC 事件解析模型

### 8.1 事件分类

定义基础事件类别：

```text
GcEventType
├── GcPause
├── YoungGc
├── MixedGc
├── FullGc
├── ConcurrentGcStart
├── ConcurrentGcPhase
├── ConcurrentGcEnd
├── AllocationFailure
├── PromotionFailure
├── EvacuationFailure
├── HumongousAllocation
├── MetaspaceGc
├── HeapResize
├── GcCause
├── GcConfiguration
├── Safepoint
├── ReferenceProcessing
└── UnknownGcEvent
```

上述类型是统一语义分类，不要求每一种日志格式都能提供全部类型。

### 8.2 GC 事件基础模型

```text
GcEvent
├── EventId
├── JVMInstanceId
├── EventType
├── CollectorType
├── GcId
├── StartTime
├── EndTime
├── Duration
├── PauseDuration
├── GcCause
├── HeapBefore
├── HeapAfter
├── MemoryRegions
├── GcPhases
├── RawRecordReferences
├── SourceMetadata
├── ParseMetadata
└── QualityMetadata
```

字段说明：

| 字段 | 说明 |
|---|---|
| EventId | 事件唯一标识 |
| JVMInstanceId | JVM 实例身份 |
| EventType | 标准化事件类型 |
| CollectorType | 垃圾收集器类型 |
| GcId | 日志中可识别的 GC 编号 |
| StartTime | 事件开始时间 |
| EndTime | 事件结束时间 |
| Duration | 事件持续时间 |
| PauseDuration | 应用暂停时间 |
| GcCause | GC 触发原因 |
| HeapBefore | GC 前堆内存信息 |
| HeapAfter | GC 后堆内存信息 |
| MemoryRegions | 内存区域数据 |
| GcPhases | GC 阶段信息 |
| RawRecordReferences | 原始日志引用 |
| SourceMetadata | 数据源信息 |
| ParseMetadata | 解析器信息 |
| QualityMetadata | 数据质量信息 |

### 8.3 GC 事件与 GC 周期

必须区分：

- GC Event：单个日志事件。
- GC Cycle：一次完整垃圾回收周期。
- GC Phase：垃圾回收周期中的一个阶段。
- GC Pause：应用线程被暂停的时间段。

一个 GC Cycle 可能包含多个 GC Event 和 GC Phase。

一个 GC Cycle 也可能包含多个 Pause。

不得将所有日志记录都直接映射成独立的完整 GC Cycle。

### 8.4 GC Cause

应尽可能提取 GC 触发原因，例如：

- Allocation Failure。
- Metadata GC Threshold。
- System.gc()。
- G1 Evacuation Pause。
- G1 Humongous Allocation。
- Ergonomics。
- Heap Inspection。
- Diagnostic Command。

具体原因由 JVM 和收集器决定。

如果日志没有明确提供 GC Cause，则设置为未知，不得根据事件类型自行推断。

---

## 9. 内存区域解析

### 9.1 基础内存指标

GC Log 可能提供以下内存指标：

| 指标 | 说明 |
|---|---|
| Heap Used Before | GC 前堆已使用空间 |
| Heap Used After | GC 后堆已使用空间 |
| Heap Capacity | 堆容量 |
| Heap Max | 最大堆容量 |
| Young Generation Used | 年轻代使用量 |
| Old Generation Used | 老年代使用量 |
| Eden Used | Eden 区使用量 |
| Survivor Used | Survivor 区使用量 |
| Metaspace Used | 元空间使用量 |
| Metaspace Capacity | 元空间容量 |
| Compressed Class Space | 压缩类空间 |
| Humongous Regions | G1 大对象区域信息 |

这些指标只有在日志确实提供时才可生成。

### 9.2 内存区域模型

```text
GcMemoryRegion
├── RegionType
├── UsedBefore
├── UsedAfter
├── CapacityBefore
├── CapacityAfter
├── MaximumCapacity
├── Unit
└── MeasurementQuality
```

`RegionType` 包括：

- Heap。
- Young。
- Old。
- Eden。
- Survivor。
- Metaspace。
- CompressedClassSpace。
- G1Region。
- HumongousRegion。
- Other。

### 9.3 内存指标单位

统一内部单位使用 Byte。

原始日志中的 KB、MB、GB 等单位必须正确转换。

转换时需要保留原始单位和原始数值，避免单位换算错误造成数据失真。

### 9.4 Before / After 语义

必须区分：

- GC 前已使用量。
- GC 后已使用量。
- GC 前容量。
- GC 后容量。
- 最大可用容量。

不能把 GC 后使用量直接理解为对象存活量的精确测量。

不能把 GC 前后容量变化直接理解为对象分配量。

### 9.5 区域语义差异

不同收集器的内存区域模型并不完全一致。

例如：

- G1 使用 Region 管理堆。
- ZGC 使用其自身的堆管理与回收机制。
- Shenandoah 具有不同的并发回收阶段。
- Serial 和 Parallel 使用传统分代区域模型。

统一模型必须保留收集器特有信息，不能为了统一而丢失关键语义。

---

## 10. GC 阶段解析

### 10.1 阶段模型

```text
GcPhase
├── PhaseId
├── GcCycleId
├── PhaseType
├── PhaseName
├── StartTime
├── EndTime
├── Duration
├── IsConcurrent
├── IsStopTheWorld
├── ParentPhaseId
├── RawRecordReferences
└── QualityMetadata
```

### 10.2 阶段分类

建议支持：

- Initial Mark。
- Root Region Scan。
- Concurrent Mark。
- Remark。
- Cleanup。
- Concurrent Cleanup。
- Prepare Mixed。
- Evacuation。
- Update References。
- Concurrent Relocation。
- Final Mark。
- Reference Processing。
- Class Unloading。

具体阶段名称与可识别能力依赖收集器和 JVM 版本。

### 10.3 Concurrent 与 Stop-The-World

必须区分：

- Concurrent Phase：与应用线程并发执行的阶段。
- Stop-The-World Phase：暂停应用线程执行的阶段。
- Mixed Phase：包含并发和暂停子阶段的复合阶段。

不能将整个 Concurrent GC Cycle 的持续时间直接视为应用暂停时间。

### 10.4 Pause Duration

Pause Duration 必须尽可能直接使用 JVM 日志提供的明确暂停时长。

如果日志只提供事件总持续时间，而没有明确的 Pause Duration：

- 不得直接将总持续时间当作暂停时间。
- 可以保存事件总持续时间。
- Pause Duration 应标记为缺失。
- 只有存在可靠的阶段时间证据时，才允许计算估计值。

估计值必须标记为 Estimated，并记录计算方法。

---

## 11. 不同垃圾收集器的解析要求

### 11.1 Serial GC

重点识别：

- Young GC。
- Full GC。
- GC Cause。
- Heap Before / After。
- GC Pause。

### 11.2 Parallel GC

重点识别：

- Parallel Scavenge。
- Parallel Old。
- Young GC。
- Full GC。
- 内存区域变化。
- GC 工作线程及相关统计（如果日志提供）。

### 11.3 CMS

重点识别：

- Initial Mark。
- Concurrent Mark。
- Concurrent Preclean。
- Remark。
- Concurrent Sweep。
- Concurrent Reset。
- Promotion Failure。
- Concurrent Mode Failure。

CMS 的并发阶段不能被误认为完整 Stop-The-World 暂停。

### 11.4 G1 GC

重点识别：

- G1 Young GC。
- G1 Mixed GC。
- Concurrent Start。
- Concurrent Mark。
- Remark。
- Cleanup。
- Prepare Mixed。
- Evacuation Failure。
- Humongous Allocation。
- Full GC。

需要支持 G1 Region 相关信息。

对于不同 JVM 版本输出的 Region 数量、Region 大小和内存区域数据，应保留原始数值与单位。

### 11.5 ZGC

重点识别：

- GC Cycle。
- Pause Mark Start。
- Concurrent Mark。
- Concurrent Mark Free。
- Pause Mark End。
- Concurrent Process Non-Strong References。
- Concurrent Reset Relocation Set。
- Concurrent Select Relocation Set。
- Concurrent Relocate。

具体阶段列表应随 JDK 版本和 ZGC 实现演进。

### 11.6 Shenandoah

重点识别：

- Concurrent GC Cycle。
- Pause Init Mark。
- Concurrent Mark。
- Pause Final Mark。
- Concurrent Evacuation。
- Pause Init Update References。
- Concurrent Update References。
- Pause Final Update References。
- Degenerated GC。
- Full GC。

具体阶段以目标 JVM 实际日志为准。

### 11.7 Epsilon GC

Epsilon GC 不执行常规垃圾回收。

解析器应识别其配置和内存分配相关日志，但不能虚构 GC 回收事件。

---

## 12. 时间语义与 JVM 实例关联

### 12.1 时间类型

GC Log 可能包含：

- Wall-clock Timestamp。
- JVM Uptime。
- Event Relative Time。
- Duration。
- Phase Duration。

这些时间不能混为一谈。

### 12.2 时间模型

```text
GcLogTimestamp
├── WallClockTime
├── JvmUptime
├── MonotonicOffset
├── TimestampPrecision
├── ClockSource
├── Timezone
└── Confidence
```

### 12.3 Wall-clock Timestamp

表示日志记录对应的系统日历时间。

可能受以下因素影响：

- 系统时钟调整。
- 时区变化。
- NTP 校时。
- 容器与宿主机时间配置。
- 日志格式精度限制。

因此，Wall-clock Timestamp 不应被视为绝对无误差的时间基准。

### 12.4 JVM Uptime

表示 JVM 启动后的相对运行时间。

在同一个 JVM 生命周期内，Uptime 通常更适合用于事件顺序和相对时间关联。

但必须注意：

- JVM 重启后 Uptime 重新开始。
- 不同 JVM 实例的 Uptime 不可直接比较。
- Uptime 与外部系统时间的映射需要启动时间或其他可靠证据。

### 12.5 JVM 实例身份

GC Log 必须关联到 JVMInstance。

建议使用以下信息建立关联：

- 用户指定的 JVM 实例。
- JVM 启动时间。
- PID。
- JVM 命令行指纹。
- Host / Container 身份。
- JVM 版本。
- 日志启动记录。
- 外部采集任务上下文。

PID 不得作为 JVMInstance 的唯一身份。

当无法确认日志属于哪个 JVM 实例时，允许创建未解析的 JVM 关联状态，不得强行绑定到当前运行的 JVM。

### 12.6 时间关联

GC Log 与以下数据源可能发生关联：

- JFR。
- JMX。
- CPU Profile。
- Thread Dump。
- Thread Profile。
- Trace / Span。
- OS Metrics。

关联结果必须包含：

- 时间来源。
- 时间精度。
- 时钟偏差估计。
- JVM 身份置信度。
- 关联方法。
- 关联置信度。

时间重叠只能作为关联线索，不得直接证明因果关系。

---

## 13. 解析质量管理

### 13.1 解析质量模型

```text
ParseQuality
├── OverallStatus
├── FormatRecognition
├── RecordCompleteness
├── EventRecognition
├── TimestampQuality
├── MemoryDataQuality
├── PhaseRecognition
├── SourceTraceability
└── Warnings
```

### 13.2 解析状态

```text
ParseStatus
├── Success
├── PartialSuccess
├── UnsupportedFormat
├── CorruptedInput
├── Failed
└── InProgress
```

### 13.3 字段质量

字段必须支持：

```text
FieldQuality
├── Exact
├── Parsed
├── Estimated
├── Inferred
├── Missing
├── Invalid
└── Unknown
```

例如：

- 日志明确提供的 Pause Duration：Exact。
- 从明确格式解析得到的 Heap Used：Parsed。
- 根据可靠阶段数据计算的估计暂停时间：Estimated。
- 根据日志标签推断的收集器类型：Inferred。
- 日志未提供的字段：Missing。

### 13.4 部分解析

出现以下情况时允许部分解析：

- 个别日志行格式未知。
- 部分多行事件缺失。
- 个别内存区域无法识别。
- 某些 GC 阶段无法解析。
- 时间戳缺失。
- 日志中存在混合格式。

部分解析结果必须保留成功解析的事件，并提供未解析记录清单。

### 13.5 未知事件

解析器必须支持 Unknown Event。

未知事件应保留：

- 原始文本。
- 原始位置。
- 时间信息（如果可解析）。
- 标签信息（如果可解析）。
- 未知原因。

未知事件不应直接被丢弃。

### 13.6 解析器版本

每个解析结果必须记录：

- Parser Name。
- Parser Version。
- Parser Build。
- Format Version。
- Java Version（如可识别）。
- Collector Type（如可识别）。
- Parsing Configuration。

后续解析器升级时，应能够判断哪些历史数据需要重新解析。

---

## 14. 大型 GC Log 处理

### 14.1 设计目标

GC Log 可能持续数天甚至数月，累计达到数 GB 或更大。

解析器不得要求将整个文件一次性加载到内存。

### 14.2 流式处理

必须支持：

```text
Read
  -> Decode
  -> AssembleRecord
  -> Parse
  -> Normalize
  -> Validate
  -> Persist
  -> Checkpoint
```

### 14.3 内存控制

支持配置：

- 最大读取缓冲区。
- 最大单条日志记录长度。
- 最大多行事件长度。
- 最大事件组装等待时间。
- 最大并发解析任务数。
- 最大单任务内存预算。
- 最大解压缩数据量。

超出限制时：

- 停止对应记录或任务的继续处理。
- 保存错误位置。
- 保留原始数据。
- 产生资源限制告警。
- 不影响其他独立解析任务。

### 14.4 压缩文件处理

支持按产品版本规划实现：

- gzip。
- zip。
- zstd（可选）。

压缩文件必须防范压缩炸弹。

至少控制：

- 解压缩后最大数据量。
- 最大压缩比。
- 解压缩时间。
- 文件数量。
- 嵌套压缩层数。

### 14.5 并行解析

多个独立文件可以并行解析。

同一文件的增量读取必须保持顺序语义。

如果日志存在跨文件轮转关系，事件合并应在完成文件身份和顺序确认后进行。

---

## 15. GC Log 与其他数据源的关联

### 15.1 关联目标

GC Log 应与统一性能数据模型中的其他数据源建立关联。

| 数据源 | 关联价值 |
|---|---|
| JMX | GC 次数、堆使用量与运行时指标对照 |
| JFR | GC 事件、对象分配、线程活动关联 |
| CPU Profile | GC 活动与 CPU 使用变化关联 |
| Thread Dump | GC 暂停与线程状态关联 |
| Thread Profile | GC 期间线程行为分析 |
| Trace / Span | GC 暂停与请求延迟的时间关联 |
| OS Metrics | GC 活动与系统资源变化关联 |
| Heap Dump | GC 后堆对象结构与内存状态分析 |

### 15.2 与 JFR 关联

当 GC Log 和 JFR 同时存在时，可以关联：

- GC 开始与结束。
- GC Pause。
- GC Cause。
- Heap Summary。
- GC Phase。
- Safepoint。
- Object Allocation。
- Thread Activity。

关联时应优先使用：

1. JVM 实例身份。
2. 事件类型。
3. 时间信息。
4. GC ID（如果双方均提供且语义兼容）。
5. 事件持续时间。

GC ID 不得在没有语义验证的情况下跨数据源直接等同。

### 15.3 与 JMX 关联

GC Log 提供事件级信息。

JMX 通常提供采样式或累计式指标。

两者需要区分：

- 事件时间。
- 采样时间。
- 累计计数。
- 采样区间。
- 统计窗口。

不能简单将 JMX 采样值与某个 GC 事件的瞬时状态视为完全一致。

### 15.4 与 Trace 关联

GC Log 没有天然的业务 Trace Context。

因此：

- 不得伪造 Trace ID。
- 不得直接将同一时间段的所有请求判定为 GC 影响请求。
- 可以标记 GC Pause 与请求 Span 时间重叠。
- 可以计算潜在受影响请求集合。
- 需要结合请求执行阶段、线程调度、暂停时间和延迟变化进一步分析。

### 15.5 关联结果模型

```text
GcCorrelation
├── CorrelationId
├── SourceEventId
├── TargetEventId
├── CorrelationType
├── CorrelationMethod
├── TimeOverlap
├── ClockUncertainty
├── JVMIdentityConfidence
├── Confidence
└── EvidenceReferences
```

---

## 16. 离线 Dump 分析接入

### 16.1 定位

GC Log 必须纳入统一 Java Dump 离线分析入口。

虽然 GC Log 与 Heap Dump、Thread Dump 的内容结构不同，但都属于可导入、可解析、可分析的离线诊断数据资产。

### 16.2 统一离线处理流程

```mermaid
flowchart TD
    A[Import Java Diagnostic Artifact] --> B[Artifact Registry]
    B --> C[Dump Type Detection]
    C --> D[Parser Registry]
    D --> E[GC Log Parser]
    E --> F[Parsed Dataset]
    F --> G[Analysis Task]
    G --> H[GC Analysis Engine]
    H --> I[Findings and Evidence]
    I --> J[Diagnostic Report]
```

### 16.3 离线处理对象

统一纳入：

- Artifact。
- Dump Type。
- Parser。
- Parse Task。
- Parsed Dataset。
- Analysis Task。
- Finding。
- Evidence。
- Diagnostic Report。

GC Log 解析器必须能够独立运行，不依赖目标 JVM 在线连接。

### 16.4 多文件分析

支持将多个 GC Log 文件作为同一个分析数据集导入。

但必须校验：

- 是否属于同一 JVM 实例。
- 文件轮转顺序。
- 时间是否连续。
- 是否存在重复记录。
- 是否存在时间跳跃。
- 是否存在日志缺失。
- 是否可能来自不同 JVM 生命周期。

不能仅因文件名相似就合并为同一 JVM 的连续日志。

### 16.5 与 Heap Dump 联合分析

GC Log 可以提供 Heap Dump 之前或之后的 GC 历史信息。

例如：

- Heap Dump 前是否发生多次 Full GC。
- 老年代是否持续增长。
- GC 后堆使用量是否长期维持高位。
- 是否出现频繁晋升。
- 是否出现分配失败。

但需要注意：

Heap Dump 是某一时刻的对象图快照，GC Log 是时间序列事件记录。两者联合分析仍不能自动证明某个对象的历史分配来源或泄漏根因。

---

## 17. 安全与生产环境保护

### 17.1 采集安全

GC Log 采集原则上属于低侵入性读取操作，但仍需要保护：

- 文件访问权限。
- 敏感路径信息。
- 日志内容。
- 目标进程信息。
- 外部日志平台凭据。

### 17.2 生产环境约束

在线采集必须避免：

- 对目标 JVM 执行不必要的诊断操作。
- 强制生成额外 GC 日志。
- 未经授权修改 JVM 启动参数。
- 未经授权调整日志级别。
- 未经授权修改日志轮转配置。
- 对目标日志目录执行删除或清理。

读取日志与修改日志配置属于不同权限等级。

### 17.3 动态修改日志配置

对于 Java 9+ Unified Logging，部分日志配置可以通过 JVM 诊断能力动态调整。

此类能力必须：

1. 明确列出目标 JVM。
2. 明确记录原始配置。
3. 说明调整后的数据量和性能开销。
4. 经过用户授权。
5. 记录操作审计。
6. 支持恢复配置（在 JVM 能力允许时）。

产品不得默认自动开启最高详细级别 GC 日志。

### 17.4 文件权限

读取 GC Log 时应遵循最小权限原则。

不得通过提升权限绕过用户或操作系统的访问控制。

---

## 18. 存储模型

### 18.1 存储分类

GC Log 数据采用分层存储：

| 数据 | 存储方式 |
|---|---|
| 原始 GC Log | 文件系统或对象存储 |
| 原始记录索引 | SQLite |
| 采集检查点 | SQLite |
| 文件元数据 | SQLite |
| 解析任务 | SQLite |
| GC Event | SQLite 或列式数据存储 |
| GC Phase | SQLite 或列式数据存储 |
| 内存区域数据 | SQLite 或列式数据存储 |
| 质量信息 | SQLite |
| 分析结果 | SQLite |
| 大型分析中间数据 | 文件系统或列式存储 |

### 18.2 核心实体

建议定义：

```text
GcLogSource
GcLogArtifact
GcLogReadCheckpoint
GcLogRecord
GcLogParser
GcLogParseTask
GcLogParsedDataset
GcEvent
GcCycle
GcPhase
GcMemoryRegion
GcLogQualityReport
GcCorrelation
```

### 18.3 SQLite 核心表建议

| 表名 | 职责 |
|---|---|
| gc_log_source | GC Log 数据源 |
| gc_log_artifact | 原始日志文件 |
| gc_log_checkpoint | 增量读取检查点 |
| gc_log_parse_task | 解析任务 |
| gc_log_dataset | 解析数据集 |
| gc_event | 标准化 GC 事件 |
| gc_cycle | GC 周期 |
| gc_phase | GC 阶段 |
| gc_memory_region | 内存区域数据 |
| gc_log_quality | 解析质量 |
| gc_correlation | 跨数据源关联 |

实际表结构应在 JPA-02-012 和 JPA-07-005 中统一定义。

### 18.4 数据保留

支持分别配置：

- 原始日志保留时间。
- 标准化事件保留时间。
- 分析结果保留时间。
- 临时解析文件保留时间。

删除标准化数据时，不应未经授权自动删除对应原始 Artifact。

---

## 19. Rust 技术实现建议

### 19.1 模块划分

建议模块：

```text
gc_log/
├── domain/
│   ├── source.rs
│   ├── artifact.rs
│   ├── record.rs
│   ├── event.rs
│   ├── cycle.rs
│   ├── phase.rs
│   ├── memory.rs
│   └── quality.rs
├── discovery/
│   ├── file_discovery.rs
│   └── format_detection.rs
├── reader/
│   ├── file_reader.rs
│   ├── stream_reader.rs
│   ├── compressed_reader.rs
│   └── tail_reader.rs
├── rotation/
│   ├── identity.rs
│   ├── rotation_manager.rs
│   └── checkpoint.rs
├── parser/
│   ├── registry.rs
│   ├── legacy/
│   ├── unified/
│   ├── g1/
│   ├── zgc/
│   ├── shenandoah/
│   ├── parallel/
│   └── serial/
├── normalizer/
│   ├── event_normalizer.rs
│   ├── phase_normalizer.rs
│   └── memory_normalizer.rs
├── timestamp/
│   ├── resolver.rs
│   └── clock_mapping.rs
├── quality/
│   ├── validator.rs
│   └── quality_report.rs
├── ingestion/
│   └── pipeline.rs
└── application/
    ├── import_service.rs
    ├── parse_service.rs
    └── tail_service.rs
```

### 19.2 核心 Trait

```rust
pub trait GcLogParser: Send + Sync {
    fn name(&self) -> &'static str;

    fn version(&self) -> &'static str;

    fn capabilities(&self) -> ParserCapability;

    fn detect(
        &self,
        context: &DetectionContext,
    ) -> DetectionResult;

    fn parse_record(
        &self,
        record: &RawLogRecord,
        context: &ParseContext,
    ) -> Result<Vec<GcEvent>, ParseError>;
}
```

文件读取接口：

```rust
pub trait GcLogReader: Send + Sync {
    async fn read_next(
        &mut self,
    ) -> Result<Option<RawLogRecord>, ReaderError>;

    async fn checkpoint(
        &self,
    ) -> Result<ReadCheckpoint, ReaderError>;
}
```

解析器注册接口：

```rust
pub trait GcLogParserRegistry: Send + Sync {
    fn register(
        &mut self,
        parser: Box<dyn GcLogParser>,
    );

    fn resolve(
        &self,
        context: &DetectionContext,
    ) -> Result<ParserSelection, RegistryError>;
}
```

以上为接口设计示例，具体异步 Trait 形式和对象安全性应在技术架构阶段确定。

### 19.3 依赖边界

GC Log 模块不应直接依赖：

- egui UI 组件。
- CLI 命令实现。
- Agent 模型调用。
- 具体报告模板。

应通过应用服务和统一领域接口对外提供能力。

### 19.4 并发设计

建议：

- 文件读取使用异步 I/O。
- 单文件事件解析保持顺序。
- 独立文件可以并行处理。
- 大型文件使用有界 Channel。
- 解析任务使用 Cancellation Token。
- 检查点采用事务性更新。
- 失败任务允许从最后完整记录恢复。

并发度应受资源预算控制，不能通过无限任务创建处理大量文件。

---

## 20. API 与服务接口

### 20.1 核心应用服务

建议提供：

```text
GcLogImportService
GcLogDiscoveryService
GcLogParseService
GcLogTailService
GcLogCheckpointService
GcLogDatasetService
GcLogQualityService
```

### 20.2 导入接口

```text
import_gc_log(
    source,
    import_options
) -> ImportResult
```

### 20.3 解析接口

```text
parse_gc_log(
    artifact_id,
    parser_options
) -> ParseTask
```

### 20.4 增量采集接口

```text
start_gc_log_tail(
    source_id,
    tail_options
) -> CollectionTask
```

### 20.5 查询接口

```text
query_gc_events(
    jvm_instance_id,
    time_range,
    filters
) -> GcEventPage
```

### 20.6 质量报告接口

```text
get_gc_log_quality(
    dataset_id
) -> GcLogQualityReport
```

接口应由应用服务层统一编排，避免 UI、CLI 和 Agent 分别实现不同解析逻辑。

---

## 21. 错误处理

### 21.1 错误分类

```text
GcLogError
├── SourceNotFound
├── SourcePermissionDenied
├── FileReadError
├── FileRotationError
├── UnsupportedCompression
├── DecompressionLimitExceeded
├── FormatDetectionFailed
├── UnsupportedFormat
├── RecordTooLarge
├── IncompleteRecord
├── ParseError
├── TimestampError
├── NormalizationError
├── CheckpointError
├── StorageError
└── ResourceLimitExceeded
```

### 21.2 错误恢复策略

| 错误 | 恢复策略 |
|---|---|
| 文件暂时不可访问 | 按策略重试 |
| 文件发生轮转 | 建立新文件读取状态 |
| 未知日志格式 | 保存原始数据并标记 |
| 单行解析失败 | 记录错误并继续 |
| 多行记录不完整 | 等待后续数据或标记截断 |
| 压缩格式不支持 | 保留 Artifact 并提示 |
| 检查点损坏 | 使用安全恢复策略重新定位 |
| 数据库写入失败 | 保留原始数据并重试 |
| 资源超限 | 暂停任务并生成告警 |

### 21.3 失败隔离

一个 GC Log 文件解析失败，不应影响其他文件或其他 JVM 的采集任务。

解析失败必须能够定位到：

- Artifact。
- Record。
- Byte Offset。
- Parser。
- Error Code。

---

## 22. 测试与验收

### 22.1 格式兼容测试

必须覆盖：

- Java 8 传统 GC Log。
- Java 11 Unified Logging。
- Java 17 Unified Logging。
- Java 21 Unified Logging。
- Java 25 Unified Logging。
- 不同收集器。
- 不同日志详细级别。
- 不同时间戳配置。

### 22.2 事件解析测试

必须验证：

- Young GC。
- Mixed GC。
- Full GC。
- Concurrent GC。
- GC Pause。
- GC Cause。
- Heap Before / After。
- Metaspace。
- GC Phase。
- Allocation Failure。
- Promotion Failure。
- 收集器特有事件。

### 22.3 轮转测试

必须覆盖：

1. JVM 轮转。
2. 文件重命名。
3. 新文件创建。
4. 文件截断。
5. 文件删除。
6. 文件压缩。
7. 多文件并行轮转。
8. 轮转期间任务重启。
9. 检查点恢复。
10. 重复记录检测。

### 22.4 时间测试

必须验证：

- Wall-clock Timestamp。
- JVM Uptime。
- 时区转换。
- 时间戳精度。
- JVM 重启。
- 时钟跳变。
- 多文件时间连续性。
- 与 JFR 时间关联。

### 22.5 资源测试

必须覆盖：

- 小型 GC Log。
- 数百 MB 日志。
- GB 级日志。
- 长时间增量采集。
- 超长单条记录。
- 大型多行事件。
- 高并发多文件导入。
- 压缩文件异常。
- 存储写入失败。

### 22.6 正确性测试

每一种已支持日志格式都应有：

- 原始样例。
- 预期事件结构。
- 预期时间。
- 预期内存值。
- 预期事件类型。
- 预期质量状态。

测试样例必须保留来源和 JVM 版本信息。

不得仅通过“解析器没有报错”认定解析正确。

### 22.7 验收标准

| 编号 | 验收项 | 标准 |
|---|---|---|
| GCLOG-001 | Java 8 格式 | 支持声明范围内的传统 GC 日志 |
| GCLOG-002 | Unified Logging | 支持声明范围内的统一日志 |
| GCLOG-003 | 多收集器 | 支持声明范围内的收集器 |
| GCLOG-004 | 事件解析 | 标准事件可正确解析 |
| GCLOG-005 | 时间语义 | Wall-clock 与 Uptime 不混淆 |
| GCLOG-006 | 内存数据 | 单位及 Before/After 语义正确 |
| GCLOG-007 | 多行事件 | 能够正确组装和恢复 |
| GCLOG-008 | 日志轮转 | 不丢失已确认完整记录 |
| GCLOG-009 | 增量读取 | 支持检查点恢复 |
| GCLOG-010 | 幂等处理 | 重试不产生重复事件 |
| GCLOG-011 | 部分解析 | 未知事件可保留 |
| GCLOG-012 | 原始追溯 | 标准化事件可追溯原始记录 |
| GCLOG-013 | 大文件 | 支持有界内存流式处理 |
| GCLOG-014 | 离线分析 | 不依赖在线 JVM 连接 |
| GCLOG-015 | 质量报告 | 能够输出解析质量报告 |
| GCLOG-016 | 安全控制 | 不未经授权修改 JVM 配置 |

---

## 23. 版本演进规划

### 23.1 V1.0

重点完成：

- Java 8 传统 GC Log。
- Java 9+ Unified Logging。
- Serial、Parallel、G1、CMS 基础解析。
- ZGC、Shenandoah 常见事件解析。
- GC Event 标准化。
- Heap Before / After。
- Pause Duration。
- GC Cause。
- 文件导入。
- 增量读取。
- 轮转处理。
- 原始日志追溯。
- SQLite 元数据管理。
- 离线分析接入。

### 23.2 V1.1

增强：

- GC Phase 完整识别。
- 更细粒度 G1 Region 分析数据。
- ZGC 和 Shenandoah 新版本事件适配。
- 高级日志质量诊断。
- 多文件时间线合并。
- 与 JFR 自动关联。
- 与 JMX 时间序列关联。

### 23.3 V1.2

增强：

- 外部日志平台适配。
- 大规模历史 GC Log 批量处理。
- GC Log 自动格式诊断。
- 解析器插件机制。
- GC 日志异常模式预识别。
- 更丰富的跨数据源关联。

### 23.4 后续演进

GC Log 分析的智能诊断、异常检测和根因分析由 JPA-04 分析引擎负责。

本规范不负责定义：

- GC 性能评分算法。
- GC 调优建议算法。
- 内存泄漏判定算法。
- GC 根因推断算法。
- GC 参数自动调整策略。

这些能力应在对应分析引擎和诊断规范中定义。

---

## 24. 架构决策记录

| 决策编号 | 决策 | 说明 |
|---|---|---|
| ADR-GCLOG-001 | 独立 GC Log 子系统 | 避免 GC Log 解析逻辑分散 |
| ADR-GCLOG-002 | 兼容 Legacy 与 Unified Logging | 覆盖不同 Java 版本 |
| ADR-GCLOG-003 | 原始数据与标准化事件分离 | 保证可追溯和重新解析 |
| ADR-GCLOG-004 | 采用流式解析 | 支持大型日志 |
| ADR-GCLOG-005 | 支持日志轮转 | 满足长期在线采集 |
| ADR-GCLOG-006 | 统一 GC Event 模型 | 支持跨版本分析 |
| ADR-GCLOG-007 | 时间语义显式化 | 避免错误关联 |
| ADR-GCLOG-008 | 解析与分析分离 | 保持职责边界 |
| ADR-GCLOG-009 | 支持离线 Dump 分析 | GC Log 可独立导入和分析 |
| ADR-GCLOG-010 | 未知事件保留 | 避免数据静默丢失 |

---

## 25. 与其他规范的职责边界

| 规范 | 职责 |
|---|---|
| JPA-03-001 | 定义整体采集架构和统一采集契约 |
| JPA-03-003 | 定义 JFR 采集和接入 |
| JPA-03-007 | 定义 HPROF 与 Heap Dump 接入 |
| JPA-03-008 | 定义 GC Log 采集、解析和标准化 |
| JPA-02-005 | 定义 GC 事件领域本体 |
| JPA-02-011 | 定义时间语义与关联规则 |
| JPA-02-012 | 定义统一性能数据模型 |
| JPA-04-006 | 定义 GC 分析引擎 |
| JPA-01-011 | 定义性能根因分析业务能力 |
| JPA-05-004 | 定义在线内存诊断操作 |

本规范只负责 GC Log 的采集、解析、标准化、质量管理及数据接入，不替代 GC 分析引擎。

---

## 26. 最终设计结论

GC Log 是 Java 性能分析平台必须具备的基础数据源，也是 Java 离线 Dump 分析能力的重要组成部分。

产品必须建立统一 GC Log 子系统，支持：

1. Java 8 传统 GC 日志。
2. Java 9+ Unified Logging。
3. 主流垃圾收集器日志。
4. 在线增量采集。
5. 文件轮转和压缩归档。
6. 大型日志流式解析。
7. GC Event、GC Cycle、GC Phase 标准化。
8. Heap Before / After 与内存区域解析。
9. Wall-clock 和 JVM Uptime 时间语义。
10. 与 JFR、JMX、Profile、Trace 和 Heap Dump 的关联。
11. 原始数据保留与解析质量管理。
12. 统一离线分析入口。

最终形成：

**GC Log Source → Raw Artifact → Parser → Unified GC Event → Analysis Dataset → GC Analysis Engine → Diagnostic Evidence**

这一架构既满足在线 JVM 性能监控，也支持历史 GC 日志离线分析，并为后续 GC 异常检测和性能根因分析提供可靠数据基础。