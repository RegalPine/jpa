# JPA-06-002 CLI 架构规范

**文档编号**：JPA-06-002  
**文档名称**：CLI 架构规范  
**所属系列**：JPA-06 应用架构  
**版本**：V1.0  
**状态**：初稿  
**技术基线**：Rust + clap + Tokio

---

## 1. 概述

### 1.1 建设背景

JVM 性能分析平台除了提供 Desktop 应用，还需要具备完整的命令行操作能力。

CLI 是平台的重要交互入口，主要服务于：

- Java 开发人员。
- JVM 性能工程师。
- SRE。
- 运维人员。
- 自动化测试系统。
- CI/CD 系统。
- 容器化部署环境。
- Agent Runtime。
- 自动化诊断工作流。

CLI 不应只是 Desktop 功能的简单命令封装，而应成为具有完整操作契约、可组合性、自动化能力和机器可读输出能力的独立应用接口。

### 1.2 建设目标

建立统一的命令行架构，覆盖：

1. JVM 发现与管理。
2. JVM 连接与能力检测。
3. JVM 实时监控。
4. CPU Profiling。
5. Memory 分析。
6. GC 分析。
7. Thread Dump 分析。
8. Lock 分析。
9. Method 分析。
10. Trace 分析。
11. JVM 内部机制分析。
12. 运行时诊断。
13. 离线文件分析。
14. 性能异常检测。
15. 根因分析。
16. 性能测试与回归。
17. 报告生成。
18. 数据导入和导出。
19. 任务管理。
20. Agent Skill 能力调用。
21. 安全策略和审计管理。

### 1.3 CLI 设计原则

| 原则 | 说明 |
|---|---|
| Scriptable | 支持 Shell 和脚本自动化 |
| Composable | 命令能够组合执行 |
| Machine Readable | 支持 JSON 等机器可读格式 |
| Stable Contract | 命令参数和输出具有稳定契约 |
| Non-interactive | 支持无交互运行 |
| Safe by Default | 默认采用低风险操作 |
| Consistent | 与 Desktop 使用统一业务能力 |
| Observable | 提供进度、状态和错误信息 |
| Automatable | 支持 CI/CD 和定时任务 |
| Agent Friendly | 支持 Agent Skill 调用 |

---

## 2. CLI 产品定位

### 2.1 产品职责

CLI 提供完整的命令行操作接口：

- 目标 JVM 发现。
- 目标 JVM 连接。
- 运行时能力检测。
- 性能数据采集。
- 离线文件分析。
- 性能诊断。
- 结果查询。
- 报告生成。
- 数据导入和导出。
- 任务管理。
- 安全操作。
- 自动化执行。

### 2.2 CLI 与 Desktop 的关系

Desktop 与 CLI 不是两套独立业务实现。

二者应共享：

- Domain。
- Application Service。
- Analysis Engine。
- Runtime Adapter。
- Data Access。
- Security Service。
- Audit Service。

区别仅在于交互入口和结果呈现方式。

```mermaid
flowchart TB
    A["Desktop"] --> D["Application API"]
    B["CLI"] --> D
    C["Agent Runtime"] --> D

    D --> E["Application Services"]
    E --> F["Domain Services"]
    E --> G["Analysis Engine"]
    E --> H["Runtime Adapters"]
    E --> I["Infrastructure"]

    G --> I
    H --> J["JVM Runtime"]
```

### 2.3 CLI 与系统命令的边界

CLI 可以调用操作系统能力完成：

- 进程发现。
- 文件访问。
- 本地网络连接。
- 系统资源检查。
- JVM Attach 前置条件检查。

但 JVM 诊断操作必须通过统一的 Runtime Adapter 和安全控制体系执行。

不得在 CLI 命令中独立实现一套未经统一治理的 JVM 操作逻辑。

### 2.4 产品命令

产品命令暂定：

```bash
jpa
```

`jpa` 是本规范使用的命令名称占位符，不代表产品正式品牌名称已经确定。

最终命令名称应在产品品牌确定后统一调整。

---

## 3. CLI 总体架构

### 3.1 分层架构

CLI 采用五层逻辑结构：

1. Command Layer。
2. Application Layer。
3. Domain Layer。
4. Execution Layer。
5. Infrastructure Layer。

```mermaid
flowchart TB
    A["Terminal / Shell"] --> B["Command Parser"]
    B --> C["Command Handler"]
    C --> D["Application Services"]

    D --> E["Domain Services"]
    D --> F["Task Coordinator"]
    D --> G["Security Service"]

    E --> H["Analysis Engine"]
    F --> I["Runtime Adapters"]
    D --> J["Data Access"]

    H --> J
    I --> K["JVM Runtime"]

    D --> L["Output Renderer"]
    L --> M["Terminal Output"]
    L --> N["JSON Output"]
    L --> O["File Output"]
```

### 3.2 Command Layer

负责：

- 命令解析。
- 参数校验。
- 参数规范化。
- 命令路由。
- 命令帮助。
- Shell 补全。
- 输出格式选择。

### 3.3 Application Layer

负责：

- 用例执行。
- 任务创建。
- 权限检查。
- 操作编排。
- 任务状态管理。
- 结果获取。
- 错误处理。

### 3.4 Domain Layer

负责：

- JVM 领域规则。
- Profile 领域规则。
- Memory 领域规则。
- GC 领域规则。
- Thread 和 Lock 领域规则。
- Trace 领域规则。
- 诊断领域规则。
- Evidence 领域规则。

### 3.5 Execution Layer

负责：

- 后台任务执行。
- 采集器调度。
- 分析任务调度。
- 并发控制。
- 超时控制。
- 取消控制。
- 资源预算。

### 3.6 Infrastructure Layer

负责：

- SQLite。
- 文件系统。
- 网络通信。
- 系统进程。
- 日志。
- 审计。
- 配置。
- 缓存。

---

## 4. 技术选型

### 4.1 命令解析

采用 Rust `clap`。

主要能力：

- Subcommand。
- Argument。
- Option。
- Value Parser。
- Environment Variable。
- Validation。
- Help。
- Shell Completion。

### 4.2 异步运行时

采用 Tokio。

用于：

- 远程 JVM 连接。
- 网络采集。
- 后台分析。
- 长时间运行任务。
- 文件导入。
- 报告生成。
- 任务状态轮询。

### 4.3 序列化

采用统一序列化层。

建议支持：

- JSON。
- YAML（可选）。
- CSV。
- NDJSON。
- Markdown。

其中 JSON 是首选机器可读格式。

### 4.4 数据存储

与 Desktop 共用本地数据存储体系：

- SQLite：元数据和索引。
- 文件系统：原始数据和分析产物。
- 列式存储：大型时间序列和事件数据。

### 4.5 输出终端

终端输出应支持：

- 纯文本。
- 表格。
- 颜色。
- 进度条。
- 结构化错误。
- 非交互模式。

当 stdout 被重定向到文件或管道时，默认关闭 ANSI 颜色和动态进度条。

---

## 5. 命令体系

### 5.1 一级命令

建议采用以下一级命令：

```text
jpa
├── version
├── doctor
├── config
├── jvm
├── monitor
├── profile
├── cpu
├── memory
├── gc
├── thread
├── lock
├── method
├── trace
├── internals
├── diagnostic
├── analyze
├── compare
├── investigate
├── test
├── data
├── task
├── report
├── agent
├── security
├── audit
└── completion
```

### 5.2 命令分组

| 命令 | 职责 |
|---|---|
| version | 版本信息 |
| doctor | 环境和依赖检查 |
| config | 配置管理 |
| jvm | JVM 目标管理 |
| monitor | JVM 指标监控 |
| profile | Profile 会话管理 |
| cpu | CPU 分析 |
| memory | 内存分析 |
| gc | GC 分析 |
| thread | 线程分析 |
| lock | 锁分析 |
| method | 方法分析 |
| trace | 调用链分析 |
| internals | JVM 内部机制分析 |
| diagnostic | 在线诊断 |
| analyze | 离线分析 |
| compare | 性能对比 |
| investigate | 根因调查 |
| test | 性能测试 |
| data | 数据管理 |
| task | 后台任务管理 |
| report | 报告生成 |
| agent | Agent 能力 |
| security | 安全管理 |
| audit | 审计管理 |
| completion | Shell 补全 |

### 5.3 命令设计原则

- 一级命令表达业务领域。
- 二级命令表达业务动作。
- 参数表达具体目标和约束。
- 不使用过深的命令层级。
- 同一领域保持统一命名。
- 命令语义必须明确。
- 破坏性操作必须明确标识。

### 5.4 增量旋钮登记（跨快照对比与观测类）

新增旋钮必须先进本表、再进 `--help`。同一语义在多个命令组出现时只允许一份实现：解析与校验住在 `jpa-application`，CLI 层只做文本到枚举的转换。两处各写一套，两侧口径必然分叉。

| 旋钮 | 宿主命令 | 取值 | 缺省行为 | 约束与退出码 |
|---|---|---|---|---|
| `--baseline PATH` | `jpa memory analyze` / `jpa report memory` | 第二份 HPROF | 不给即单次快照，报告不产出 `## 跨 dump 对比` 段 | 成本 = **两次完整分析**（两份都要重解析、重建图、重建支配树），本轮没有持久化边表；`--top` / `--policy` / `--memory-limit` 同时作用于两侧，不接受分开调；与 `--file` 指同一份文件 → rc=2 |
| `--second-file PATH` | `jpa thread *` / `jpa lock *` / 对应 `report *` | 第二份 Thread Dump | 线程侧不产出生命周期迁移，锁侧一律判「只有单次快照」 | 与 `--baseline` 同语义而不同名，因为线程侧的比较对象是「另一份 dump」而不是「基线窗口」；一份文件内含多份快照时仍可再给第二份文件 |
| `--extra-pool-prefix PATTERN`（可重复） | `jpa thread *` / `jpa lock *` / `jpa report thread` | 池命名模式：`*` 匹配任意一段、`#` 匹配一段数字，**不是正则** | 只用内置池命名表 | 内置表先匹配，未命中才轮到本项；两条都没命中才退回通用切分。生效的模式随报告回显，不接受静默改写内置口径 |
| `--extra-singleton-rule CLASS=MAX`（可重复） | `jpa memory analyze` / `jpa report memory` | 单例类观察规则；只有前缀 `!` 才允许覆盖内置上限 | 只用内置清单 | 内置表先匹配；与内置同名且未加 `!` 的条目被丢弃并写进 caveats（静默采纳等于静默改写口径）。配置层的 `analysis.singleton_rules` 同样生效，同名时本 flag 优先 |
| `--sniff-symptom` | `jpa root-cause analyze` / `jpa report diagnosis` | 开关 | 症状只由 `--problem` 文本反查 | 与 `--symptom` 互斥（clap `conflicts_with`）；嗅探得到的症状是**工具推断**而非用户申报，结论态上限因此压到 `POSSIBLE`，永不升级为确认 |
| `--sniff-input PATH`（可重复） | 同上 | 已分析报告 JSON | 不开 `--sniff-symptom` 时不可给（clap `requires`） | 只读 `jpa report <域> --format json` 的产物，不重跑分析；同一域给多份时按**最后一份**判定——观测面与报告是 1:1，跨份聚合属于 `jpa report timeline` |
| `--memory PATH` / `--thread PATH`（皆可重复） | `jpa report timeline` | 已分析报告 JSON | 至少给一个，否则 rc=2 | 见 §20.5 |
| `--hprof PATH` / `--thread-dump PATH` / `--root-cause PATH`（皆可重复） | `jpa report generate` | 已落盘报告产物 | 三组全空 → rc=2 | 见 §20.6 |

一条纪律：**旋钮只描述「取哪些输入、按哪张表匹配」，不承载判定**。凡是「要不要下结论」的开关都属于分析层（JPA-04-011 / JPA-04-012），CLI 层不接受把闸门做成参数——那等于让调用方自选安全边界。

---

## 6. JVM 管理命令

### 6.1 命令结构

```bash
jpa jvm list
jpa jvm discover
jpa jvm inspect
jpa jvm connect
jpa jvm disconnect
jpa jvm capabilities
jpa jvm status
```

### 6.2 JVM 发现

```bash
jpa jvm discover
```

支持：

- 本地进程发现。
- 指定用户进程发现。
- 容器环境 JVM 发现。
- 远程 JVM 注册发现。
- 已知 JVM 实例查询。

### 6.3 JVM 查询

```bash
jpa jvm list --format table
jpa jvm list --format json
```

### 6.4 JVM 详情

```bash
jpa jvm inspect --target <jvm-id>
```

返回：

- JVM Instance ID。
- PID。
- Process Start Time。
- JVM Vendor。
- JVM Version。
- Java Home。
- JVM Arguments（按权限控制）。
- Heap 配置。
- GC 类型。
- 容器信息。
- Attach 能力。
- JMX 能力。
- JFR 能力。

### 6.5 能力检测

```bash
jpa jvm capabilities --target <jvm-id>
```

应分别报告：

- Supported。
- Unsupported。
- Restricted。
- Unknown。

不能把未检测到能力直接判定为不支持。

---

## 7. 监控命令

### 7.1 命令结构

```bash
jpa monitor start
jpa monitor status
jpa monitor show
jpa monitor stop
jpa monitor export
```

### 7.2 启动监控

```bash
jpa monitor start \
  --target <jvm-id> \
  --interval 5s \
  --duration 10m
```

### 7.3 监控指标

支持：

- Heap Used。
- Heap Committed。
- Metaspace。
- Code Cache。
- Direct Memory。
- Process CPU。
- JVM CPU。
- Thread Count。
- GC Count。
- GC Time。
- Class Loading。
- Compilation。
- Safepoint。

### 7.4 实时监控

```bash
jpa monitor show --target <jvm-id> --watch
```

`--watch` 用于持续刷新。

非交互终端环境下，应支持固定间隔文本输出或 NDJSON 输出。

### 7.5 监控安全

监控默认采用低开销采集方式。

需要动态 Attach 或高开销采集能力时，必须明确显示采集方式和风险等级。

---

## 8. CPU Profiling 命令

### 8.1 命令结构

```bash
jpa profile start
jpa profile status
jpa profile stop
jpa profile list
jpa profile inspect
jpa profile export
```

### 8.2 CPU Profile

```bash
jpa profile start \
  --target <jvm-id> \
  --type cpu \
  --duration 60s \
  --output ./profile
```

### 8.3 Wall-clock Profile

```bash
jpa profile start \
  --target <jvm-id> \
  --type wall-clock \
  --duration 60s
```

### 8.4 Profile 类型

支持：

- CPU。
- Wall-clock。
- Allocation。
- Lock。
- Off-CPU。

具体能力由采集器和 JVM 版本决定。

### 8.5 采样配置

支持：

- Sampling Interval。
- Thread Scope。
- Sampling Mode。
- Duration。
- Event Limit。
- Resource Budget。

### 8.6 Profile 分析

```bash
jpa cpu analyze --input ./profile
jpa cpu flamegraph --input ./profile --output flamegraph.svg
jpa cpu top --input ./profile --limit 30
```

必须区分：

- CPU Time。
- Wall-clock Time。
- Sample Count。
- Invocation Count。
- Self Weight。
- Total Weight。

采样次数不能被解释为精确方法调用次数。

### 8.7 差分分析

```bash
jpa cpu diff \
  --baseline ./baseline.profile \
  --current ./current.profile
```

应验证：

- 采样类型一致性。
- Profile 采集方式。
- 时间窗口。
- JVM 版本。
- 工作负载可比性。

---

## 9. 内存分析命令

### 9.1 命令结构

```bash
jpa memory summary
jpa memory dump
jpa memory analyze
jpa memory histogram
jpa memory dominator
jpa memory references
jpa memory leaks
```

### 9.2 内存概览

```bash
jpa memory summary --target <jvm-id>
```

### 9.3 Heap Dump

```bash
jpa memory dump \
  --target <jvm-id> \
  --output ./heap.hprof
```

Heap Dump 属于高风险操作。

必须执行：

- 身份验证。
- 目标校验。
- 风险评估。
- 权限检查。
- 审批检查。
- 磁盘空间检查。
- 文件安全策略检查。

### 9.4 离线分析

```bash
jpa memory analyze --input ./heap.hprof
jpa memory histogram --input ./heap.hprof
jpa memory dominator --input ./heap.hprof
jpa memory references --input ./heap.hprof --object <object-id>
jpa memory leaks --input ./heap.hprof
```

### 9.5 结果语义

必须区分：

- Shallow Size。
- Retained Size。
- Object Count。
- Reference Count。
- GC Root Path。
- Dominator Relationship。

单次 Heap Dump 不能单独证明历史对象分配过程或内存泄漏。

---

## 10. GC 分析命令

### 10.1 命令结构

```bash
jpa gc summary
jpa gc analyze
jpa gc timeline
jpa gc compare
```

### 10.2 GC Log 分析

```bash
jpa gc analyze --input ./gc.log
```

### 10.3 GC 指标

包括：

- GC Count。
- GC Duration。
- Pause Duration。
- Allocation Rate。
- Promotion Rate。
- Heap Occupancy。
- Old Generation Occupancy。
- Full GC Frequency。
- Concurrent Cycle Duration。

### 10.4 时间线

```bash
jpa gc timeline --input ./gc.log --output ./gc-timeline.json
```

### 10.5 差分比较

```bash
jpa gc compare \
  --baseline ./baseline-gc.log \
  --current ./current-gc.log
```

应明确 JVM 版本、GC 类型和日志格式兼容性。

---

## 11. 线程与锁分析命令

### 11.1 线程命令

```bash
jpa thread dump
jpa thread list
jpa thread inspect
jpa thread analyze
jpa thread compare
```

### 11.2 获取 Thread Dump

```bash
jpa thread dump \
  --target <jvm-id> \
  --output ./threads.txt
```

### 11.3 线程分析

```bash
jpa thread analyze --input ./threads.txt
```

支持：

- Thread State。
- CPU Time。
- Blocked Time。
- Waiting Time。
- Stack Frame。
- Thread Pool。
- Virtual Thread。
- Carrier Thread。

### 11.4 锁分析

```bash
jpa lock analyze --input ./threads.txt
jpa lock contention --target <jvm-id>
jpa lock deadlocks --target <jvm-id>
```

### 11.5 线程比较

```bash
jpa thread compare \
  --baseline ./thread-1.txt \
  --current ./thread-2.txt
```

必须区分：

- RUNNABLE 与实际 CPU 消耗。
- Monitor BLOCKED 与显式锁等待。
- Virtual Thread 与 Carrier Thread。

单次 Thread Dump 不能充分证明持续性死锁、活锁或饥饿。

---

## 12. 方法与调用链分析命令

### 12.1 方法命令

```bash
jpa method top
jpa method inspect
jpa method callers
jpa method callees
jpa method tree
jpa method diff
```

### 12.2 方法热点

```bash
jpa method top \
  --input ./profile \
  --metric self-time \
  --limit 30
```

### 12.3 调用树

```bash
jpa method tree \
  --input ./profile \
  --root <method-id>
```

### 12.4 调用链命令

```bash
jpa trace list
jpa trace inspect
jpa trace waterfall
jpa trace compare
jpa trace export
```

### 12.5 Trace 查询

```bash
jpa trace inspect --trace-id <trace-id>
```

### 12.6 Trace 分析

```bash
jpa trace waterfall \
  --trace-id <trace-id> \
  --output ./trace.json
```

支持：

- Trace Tree。
- Span。
- Critical Path。
- Latency Breakdown。
- Slow Span。
- Error Analysis。
- Service Dependency。

### 12.7 Trace 与方法关联

关联结果必须保留：

- 关联来源。
- 时间精度。
- 线程上下文。
- Trace Context。
- 关联置信度。

不能将时间重叠直接作为方法与 Span 的调用关系证据。

---

## 13. JVM 内部机制分析命令

### 13.1 命令结构

```bash
jpa internals jit
jpa internals compilation
jpa internals deoptimization
jpa internals safepoint
jpa internals class-loading
jpa internals code-cache
```

### 13.2 JIT 分析

```bash
jpa internals jit --input ./recording.jfr
```

### 13.3 Safepoint 分析

```bash
jpa internals safepoint --input ./recording.jfr
```

### 13.4 分析内容

支持：

- C1/C2 编译。
- Tiered Compilation。
- Inlining。
- Deoptimization。
- Code Cache。
- Class Loading。
- Class Unloading。
- Safepoint。
- VM Operation。

必须区分 Safepoint 到达时间、Safepoint 停顿时间和 GC Pause。

---

## 14. 在线诊断命令

### 14.1 命令结构

```bash
jpa diagnostic plan
jpa diagnostic start
jpa diagnostic status
jpa diagnostic inspect
jpa diagnostic pause
jpa diagnostic resume
jpa diagnostic cancel
jpa diagnostic stop
```

### 14.2 诊断计划

```bash
jpa diagnostic plan \
  --target <jvm-id> \
  --goal "investigate high CPU usage"
```

计划阶段应只生成诊断建议，不应默认执行高风险操作。

### 14.3 诊断执行

```bash
jpa diagnostic start \
  --plan <plan-id> \
  --approval <approval-id>
```

审批参数仅用于引用已有授权记录，不能由命令参数伪造审批结果。

### 14.4 诊断模式

支持：

- OBSERVE。
- LOW_OVERHEAD。
- TARGETED。
- ENHANCED。
- COMPOSITE。

### 14.5 诊断状态

```bash
jpa diagnostic status --task <task-id>
```

### 14.6 停止诊断

```bash
jpa diagnostic stop --task <task-id>
```

停止命令应返回实际停止状态。

如果无法确认目标 JVM 中的探针或 Recording 已停止，应明确返回 UNKNOWN 或 PARTIAL。

---

## 15. 离线分析命令

### 15.1 命令结构

```bash
jpa analyze jfr
jpa analyze hprof
jpa analyze gc-log
jpa analyze thread-dump
jpa analyze profile
jpa analyze trace
```

### 15.2 文件分析

```bash
jpa analyze jfr --input ./recording.jfr
jpa analyze hprof --input ./heap.hprof
jpa analyze gc-log --input ./gc.log
jpa analyze thread-dump --input ./threads.txt
```

### 15.3 统一分析结果

所有离线分析任务应生成统一的 Analysis Result。

至少包括：

- Analysis ID。
- Input Artifact。
- Parser Version。
- Engine Version。
- Analysis Configuration。
- Findings。
- Evidence。
- Warnings。
- Data Quality。
- Completion Status。

### 15.4 输入文件保护

原始文件默认只读。

分析过程不能修改输入文件。

对于解析失败或不完整数据，应保留原始错误和数据质量信息。

---

## 16. 性能比较与根因调查命令

### 16.1 性能比较

```bash
jpa compare profile
jpa compare gc
jpa compare memory
jpa compare trace
jpa compare metrics
```

### 16.2 比较结果

应包括：

- Baseline。
- Current。
- Metric Differences。
- Relative Changes。
- Statistical Significance。
- Practical Significance。
- Data Quality。
- Environment Compatibility。

### 16.3 根因调查

```bash
jpa investigate create
jpa investigate analyze
jpa investigate inspect
jpa investigate report
```

### 16.4 调查输入

支持：

- JVM Metrics。
- CPU Profile。
- Heap Analysis。
- GC Events。
- Thread Dump。
- Lock Events。
- Method Analysis。
- Trace。
- JVM Internal Events。
- Existing Findings。

### 16.5 根因结果

必须支持：

- CONFIRMED。
- PROBABLE。
- POSSIBLE。
- INCONCLUSIVE。
- UNKNOWN。
- REJECTED。

不能强制每次调查输出唯一根因。

---

## 17. 性能测试命令

### 17.1 命令结构

```bash
jpa test create
jpa test run
jpa test status
jpa test compare
jpa test report
```

### 17.2 测试类型

支持：

- Benchmark。
- Load Test。
- Stress Test。
- Capacity Test。
- Soak Test。
- Regression Test。

### 17.3 测试执行

```bash
jpa test run \
  --scenario <scenario-id> \
  --duration 10m \
  --output ./test-run
```

### 17.4 测试结果

至少包括：

- Throughput。
- Request Rate。
- Response Time。
- P50。
- P90。
- P95。
- P99。
- Error Rate。
- Timeout Rate。
- CPU。
- Memory。
- GC。
- Thread。
- Lock。
- Profile。

测试环境和负载上下文必须保存，避免将不可比的测试结果直接比较。

---

## 18. 数据管理命令

### 18.1 命令结构

```bash
jpa data import
jpa data list
jpa data inspect
jpa data export
jpa data verify
jpa data delete
```

### 18.2 数据导入

```bash
jpa data import --input ./recording.jfr
```

### 18.3 数据查询

```bash
jpa data list --type profile
jpa data inspect --id <artifact-id>
```

### 18.4 数据导出

```bash
jpa data export \
  --id <artifact-id> \
  --format json \
  --output ./result.json
```

### 18.5 数据删除

```bash
jpa data delete --id <artifact-id>
```

删除操作必须：

- 检查引用关系。
- 检查数据保留策略。
- 检查是否存在 Legal Hold。
- 执行权限验证。
- 生成审计事件。

### 18.6 数据校验

```bash
jpa data verify --id <artifact-id>
```

支持文件完整性、元数据一致性和 Artifact 引用关系校验。

---

## 19. 后台任务管理命令

### 19.1 命令结构

```bash
jpa task list
jpa task inspect
jpa task status
jpa task cancel
jpa task logs
jpa task result
```

### 19.2 任务查询

```bash
jpa task list --status running
```

### 19.3 任务详情

```bash
jpa task inspect --id <task-id>
```

### 19.4 任务取消

```bash
jpa task cancel --id <task-id>
```

### 19.5 任务结果

```bash
jpa task result --id <task-id>
```

### 19.6 任务恢复

如果任务具备可恢复能力，可以支持：

```bash
jpa task resume --id <task-id>
```

是否支持恢复必须由具体任务类型决定。

不能假设所有采集和分析任务都可以从中断点恢复。

---

## 20. 报告命令

### 20.1 命令结构

```bash
jpa report create
jpa report list
jpa report inspect
jpa report export
```

### 20.2 报告生成

```bash
jpa report create \
  --analysis <analysis-id> \
  --format markdown \
  --output ./report.md
```

### 20.3 报告格式

支持：

- Markdown。
- HTML。
- PDF。
- JSON。

### 20.4 报告内容

包括：

- Executive Summary。
- Environment。
- Analysis Scope。
- Findings。
- Evidence。
- Root Cause Candidates。
- Performance Impact。
- Confidence。
- Limitations。
- Recommendations。
- Verification Plan。

报告必须保留数据来源和分析版本。

### 20.5 跨快照时间轴子命令契约

```bash
jpa report memory --file a.hprof --format json --out a.json
jpa report memory --file b.hprof --format json --out b.json
jpa report lock --file d.txt --format json --out lock.json
jpa report timeline --memory a.json --memory b.json --lock lock.json --format markdown --out timeline.md
```

| 项 | 规定 |
|---|---|
| 定位 | **只读已分析 JSON 的聚合层**，不解析 HPROF、不建对象图、不算支配树。任何「顺手再分析一次」的实现都违反成本口径 |
| 输入 | `--memory` / `--thread` / `--lock`，各自可重复；给的都是 `jpa report <域> --format json` 落盘的产物 |
| 域的分块 | 内存块、线程块、锁块**分别成段不混排**：三域的采集时刻不同源（HPROF 文件头 / 未进产品视图的 thread dump 时间行 / 锁报告根本不含时刻），跨域没有共同时钟 |
| 锁侧读数口径 | 只取**四个计数**：`graph.lock_count`、`contention.records`、`len(contention.hotspots)`、其中最挤一把的 `distinct_waiters`。时长有四口径红线（JPA-04-007 §9.1），相加即失口径，**不得进时间轴**；`contention.records` 不区分获取阻塞与条件等待，切这一刀的是锁报告热点榜的「等待形态 / 含获取阻塞」两列，本层不重做判定 |
| 排轴依据 | `ordering_basis` 两档：`HEADER_TIMESTAMP`（HPROF 头时间可用）/ `FILE_NAME`（退化为文件名序）。缺时间戳就落 `FILE_NAME` 并**在报告里点名这是退化**，不猜时间、不合成时间；一旦混入 `--thread` / `--lock` 输入，整表必须落 `FILE_NAME` |
| 空档语义 | 某份里没有的读数排成 `—` 而**不是 0**；锁热点榜为空时「最挤一把的等待者」也是空档（「一把锁都没进榜」与「榜上有锁但没人等」是两件事） |
| 全部输入读不通 | rc=12 |
| 部分输入读不通 | rc=17，且每一份输入都要在 `## 输入回执` 里被点名（用没用、为什么没用） |
| 一个输入都没给 | rc=2 |
| Markdown 段 | `## 输入回执` / `## 逐份读数` / `## 不可达占比走势` / `## 口径注意事项` |
| JSON 信封 | `kind` = `jpa-timeline-report`，`schema_version` = 2（v2 起 `points[]` 带锁侧四列），`conclusion.partial` 与退出码同源 |
| 规模上限 | K ≤ 8 走「每次重解析 + hash join」；K > 8 的持久化边表（CSR）属于架构裁定范围，不由本命令悄悄放宽 |

### 20.6 综合报告装订子命令契约

```bash
jpa report generate --hprof memory.md --thread-dump thread.md --lock lock.md --root-cause rc.md
jpa --json report generate --hprof memory.json --hprof memory.md --lock lock.json --symptom contention --out report.json
```

| 项 | 规定 |
|---|---|
| 定位 | **装订层，不是第二套分析**。五段（采集时间轴 / 线程与锁 / 内存 / 根因 / 建议与待采集清单）各自照搬对应报告的正文，本层不新增判定 |
| 输入形态 | `.md` 提供正文，`.json` 提供机器事实（时间轴取数、症状回显）。原始 `.hprof` / `.txt` 一律记为「读不出来」的回执条目，**不静默丢弃** |
| 路由口径 | 按文档的 `kind` 而不是按参数名路由。三域为内存 / 线程 / 锁；锁的 `.md` 装订进既有的「线程与锁」段（段名如此），**不新开第六段**，故 `presence` 仍五键、`schema_version` 仍 1 |
| 缺席语义 | 某段没有输入 → 渲染一行固定话术 `> 本节数据未提供，无法给出结论`。绝不静默少一段：缺席必须被读成「没数据」，不能被读成「没问题」 |
| 标题层级 | 嵌入正文的 ATX 标题整体降一级（跳过代码围栏，行内 `#tag` 一类文本不动），保证全文只有一个 H1 |
| 输出 | `--format json` 顶层即信封（`kind` = `jpa-composite-report`、`schema_version` = 1、`presence` 五个布尔）；`markdown` 为单一文档。`--out` 落盘固定 UTF-8 无 BOM，不受终端码页影响 |
| 症状 | `--symptom` 取 `diagnose --symptom` 的十档（大小写不敏感），非法取值 rc=2 且错误消息点名 `--symptom` 与该域可用取值；省略则走 M2 嗅探。申报值原样回显为 `DECLARED` |
| 回执 | `presence` + `disclosures[]` 两个出口都可见（JSON 顶层、Markdown `## 装订回执`）。**回执不只留在退出码**，见 §23.1.1 |
| 退出码 | 五段齐全且无披露项 → 0；否则 17。四组输入全空 → 2，且话术点名产生产出物的命令（`report memory` 等） |

**为什么装订层吃 Markdown 正文而不是重建 DTO**：`crates/report/src/model/*.rs` 里散布着 `pub 字段: &'static str` 形态的标签（数十处），serde 无法把它们反序列化成 `'static`。硬拼 DTO 等于给每个域再写一张词量表——那就是第二个真相。故正文照搬、机器事实从 JSON 读，各守一处。

---

## 21. 输出格式规范

### 21.1 输出模式

支持：

```bash
--format table
--format text
--format json
--format jsonl
--format csv
--format yaml
```

其中 JSON 为主要机器接口，JSONL 适用于持续事件流。

### 21.2 JSON 输出

统一使用稳定结构：

```json
{
  "schema_version": "1.0",
  "command": "jvm.list",
  "status": "success",
  "data": [],
  "warnings": [],
  "errors": [],
  "metadata": {
    "execution_id": "execution-id",
    "timestamp": "2026-11-22T00:00:00Z"
  }
}
```

实际时间应使用真实执行时间，示例时间仅用于说明结构。

### 21.3 字段兼容性

- 字段名保持稳定。
- 时间统一使用 ISO 8601。
- 数值单位必须明确。
- 空值与零值必须区分。
- 不支持的字段不得伪造。
- 新增字段应保持向后兼容。
- 枚举值必须有稳定语义。

### 21.4 数值单位

建议显式提供：

- bytes。
- nanoseconds。
- milliseconds。
- seconds。
- count。
- percentage。
- samples。
- events。

不能仅输出一个无单位的数值。

### 21.5 输出通道

| 通道 | 用途 |
|---|---|
| stdout | 主要结果 |
| stderr | 错误和诊断信息 |
| 文件 | 大型结果和报告 |
| NDJSON Stream | 实时事件输出 |

### 21.6 大型输出

大型分析结果默认写入文件或 Artifact。

CLI 可以返回：

- Artifact ID。
- 文件位置。
- 记录数量。
- 数据大小。
- 数据完整性状态。

不应无条件向终端输出百万级对象或调用栈记录。

---

## 22. 交互模式与非交互模式

### 22.1 交互模式

交互模式可以提供：

- 参数补全。
- 选择列表。
- 操作确认。
- 进度显示。
- 结果摘要。

### 22.2 非交互模式

支持：

```bash
--no-interactive
```

或由运行环境自动识别非 TTY。

非交互模式必须：

- 不等待键盘输入。
- 不启动交互式选择器。
- 不依赖终端颜色。
- 不依赖终端尺寸。
- 明确处理缺失参数。
- 对需要授权的操作返回明确错误。

### 22.3 确认参数

对于高风险操作，可提供：

```bash
--yes
```

但 `--yes` 只能跳过普通交互确认，不能跳过：

- 身份认证。
- 权限检查。
- 安全策略。
- 必要审批。
- 风险控制。
- 审计记录。

### 22.4 自动化执行

CLI 必须支持：

- Shell Script。
- CI/CD Pipeline。
- Scheduled Task。
- Container Job。
- Agent Tool Invocation。

---

## 23. 退出码规范

### 23.1 统一退出码

| 退出码 | 含义 |
|---|---|
| 0 | 操作成功 |
| 1 | 通用执行失败 |
| 2 | 参数错误 |
| 3 | 配置错误 |
| 4 | 目标不存在 |
| 5 | 目标不可达 |
| 6 | 能力不支持 |
| 7 | 权限不足 |
| 8 | 授权或审批缺失 |
| 9 | 安全策略拒绝 |
| 10 | 资源限制 |
| 11 | 数据解析失败 |
| 12 | 数据不完整 |
| 13 | 操作超时 |
| 14 | 操作取消 |
| 15 | 存储错误 |
| 16 | 审计错误 |
| 17 | 部分成功 |
| 18 | 状态未知 |

### 23.1.1 rc=17 的用户披露位置

`17` 表示「部分成功，结果可用但不完整」，它**不是失败**。在流水线与图形界面里退出码常常看不见，因此每一处 17 都必须在产物内部留下一句人能读的解释——只改退出码不算完成披露。

| 披露位置 | 何时生效 | 内容 |
|---|---|---|
| stderr `jpa: …` | 任何走错误路径的非零退出 | 一句摘要 + `ExitCode::guidance()` 的下一步建议 |
| `jpa doctor` 末尾「退出码速查表」 | 每次自检 | 遍历 kernel `ExitCode::ALL`（零新数据源），缺省只列 0 / 2 / 17 加本次实际码值，`--verbose` 出全 19 档 |
| JSON 信封 `conclusion{code,label,partial}` | 各域报告 | `partial` 与退出码同源，机器可判完整性；CPU 报告额外带 `guidance` |
| Markdown `## 口径注意事项` | memory / gc / thread / lock / timeline | 逐条说明少了哪一块、为什么少 |
| Markdown `## 输入回执` | `report timeline` | 每份输入用没用、为什么没用 |
| Markdown `## 装订回执` + JSON `disclosures[]` | `report generate` | 读不出来的产物、`kind` 不一致、缺席段的成因 |
| Markdown `## 缺口与局限` | `root-cause analyze` / `report diagnosis` | 证据装载缺口与置信度上限 |
| `docs/reports/离线分析口径 FAQ.md` | 常驻 | 口径问答与「为什么不是 0」的入口，`jpa doctor` 速查表末尾直接指向它 |

一条纪律：**产生 17 的代码路径必须同时产出上表某一行文字**。只改退出码不写披露的实现，等于把「部分成功」降级成用户眼里的「莫名成功」或「莫名失败」。

### 23.2 退出码原则

- 成功必须返回 0。
- 参数错误必须返回明确非零码。
- 权限拒绝不能返回成功。
- 部分成功应使用独立退出码。
- 任务已提交不代表任务执行成功。
- 异步任务执行结果应由任务查询命令或任务等待机制返回。

### 23.3 异步命令

例如：

```bash
jpa profile start --target <jvm-id> --async
```

可以返回：

```json
{
  "status": "accepted",
  "task_id": "task-id"
}
```

此时退出码表示任务是否成功提交，不表示 Profile 已成功完成。

---

## 24. 异步任务与等待机制

### 24.1 同步执行

对于短时间任务，默认同步执行。

### 24.2 异步执行

对于长时间任务，支持：

```bash
--async
```

### 24.3 等待任务

```bash
jpa task wait --id <task-id> --timeout 300s
```

### 24.4 任务状态查询

```bash
jpa task status --id <task-id> --watch
```

### 24.5 断开与恢复

CLI 退出不应默认导致后台任务取消。

任务是否继续运行由任务执行模式决定：

- FOREGROUND。
- BACKGROUND。
- DETACHED。

### 24.6 任务持久化

对于需要跨进程继续运行的任务，必须将：

- Task ID。
- Task State。
- Execution Context。
- Resource Lease。
- Target Identity。
- Result Reference。

持久化保存。

重启后必须重新验证目标 JVM 身份和资源状态。

---

## 25. 配置管理

### 25.1 配置来源

支持：

1. 命令行参数。
2. 环境变量。
3. 配置文件。
4. 系统默认配置。

### 25.2 优先级

```text
CLI Arguments
      >
Environment Variables
      >
Configuration File
      >
Built-in Defaults
```

### 25.3 配置命令

```bash
jpa config show
jpa config get
jpa config set
jpa config validate
jpa config path
```

### 25.4 配置内容

包括：

- Database Path。
- Artifact Storage Path。
- Default Output Format。
- JVM Connection Settings。
- Network Settings。
- Task Resource Budget。
- Default Sampling Settings。
- Security Settings。
- Audit Settings。
- Agent Settings。

### 25.5 敏感配置

密码和令牌不能以明文写入普通配置文件。

应优先采用操作系统安全凭据存储。

环境变量仅作为可控部署场景的凭据注入方式，不应成为唯一长期密钥管理机制。

### 25.6 配置校验

配置加载后必须进行：

- 结构校验。
- 类型校验。
- 路径校验。
- 资源预算校验。
- 安全策略校验。

---

## 26. 安全与权限架构

### 26.1 安全集成

CLI 必须接入统一安全控制平面。

所有操作都应经过统一授权接口。

### 26.2 风险等级

沿用 JPA-05-007：

- R0。
- R1。
- R2。
- R3。
- R4。

### 26.3 操作保护

| 操作 | 安全要求 |
|---|---|
| JVM List | 基础权限 |
| JVM Inspect | 目标访问权限 |
| JMX Read | 连接授权 |
| CPU Profile | 风险评估 |
| Thread Dump | 诊断权限 |
| Heap Dump | 高风险审批 |
| Dynamic Probe | 高风险审批 |
| Agent Load | 严格授权 |
| Data Export | 数据分类检查 |
| Data Delete | 删除授权和审计 |
| Security Config Change | 管理权限 |

### 26.4 本地权限

CLI 必须识别：

- 当前操作系统用户。
- 进程所属用户。
- JVM 所属用户。
- Attach 权限。
- 文件读写权限。
- 容器访问权限。

不能通过自动提权绕过目标 JVM 的安全边界。

### 26.5 生产环境保护

生产环境高风险操作必须经过：

- 目标确认。
- 环境识别。
- 风险评估。
- 权限验证。
- 授权审批。
- 资源预算。
- 审计记录。

### 26.6 破坏性操作

对于删除、覆盖、停止等操作：

- 明确目标。
- 显示影响范围。
- 提供预览。
- 支持显式确认。
- 记录操作结果。

---

## 27. 审计架构

### 27.1 审计范围

CLI 必须审计：

- 命令执行。
- 命令参数摘要。
- 操作主体。
- 目标 JVM。
- 风险等级。
- 授权结果。
- 审批结果。
- 操作结果。
- 资源使用。
- 文件导出。
- 数据删除。
- 安全配置修改。

### 27.2 敏感参数过滤

不得将以下信息直接写入审计记录：

- Password。
- Access Token。
- Private Key。
- Credential。
- 原始业务请求正文。
- 敏感对象内容。

### 27.3 审计失败

高风险操作在审计无法可靠持久化时，原则上不得启动。

紧急停止操作不能因为普通审计服务故障而被阻止，应使用本地持久化缓冲记录。

### 27.4 命令执行 ID

每次 CLI 进程执行生成 Execution ID。

每个命令操作生成 Operation ID。

关联：

- Execution ID。
- Operation ID。
- Task ID。
- Session ID。
- JVM Instance ID。
- Audit Event ID。

---

## 28. Agent Skill 集成

### 28.1 集成定位

CLI 是 Agent Skill 可以使用的应用接口之一，但 Agent Skill 不应简单等同于调用任意 CLI 命令。

Skill 必须定义受控能力契约。

### 28.2 能力调用

例如：

```text
jvm.inspect
profile.cpu.start
profile.cpu.analyze
memory.heap.analyze
thread.dump
gc.analyze
trace.inspect
diagnostic.plan
diagnostic.execute
investigation.create
report.generate
```

### 28.3 参数校验

Agent 调用时必须验证：

- 能力 ID。
- 参数 Schema。
- 目标身份。
- 操作风险。
- 权限。
- 资源预算。
- 用户授权。

### 28.4 结构化结果

Agent 接口应优先返回：

- Status。
- Task ID。
- Result Reference。
- Findings。
- Evidence References。
- Warnings。
- Errors。

### 28.5 安全边界

Agent 不应获得任意 Shell 执行权限。

应优先通过显式注册的 Application Capability 调用核心功能。

### 28.6 CLI 作为 Agent 接口的限制

如果 Agent Skill 使用 CLI 作为调用桥接，应采用：

- 固定可执行程序。
- 固定命令白名单。
- 参数结构化传递。
- 不经 Shell 拼接执行。
- 输出大小限制。
- 超时限制。
- 退出码检查。
- 审计关联。

不能将不可信输入拼接到 Shell 命令字符串中。

---

## 29. 错误处理与诊断

### 29.1 错误分类

- COMMAND_ERROR。
- ARGUMENT_ERROR。
- CONFIGURATION_ERROR。
- AUTHENTICATION_ERROR。
- AUTHORIZATION_ERROR。
- JVM_CONNECTION_ERROR。
- CAPABILITY_ERROR。
- COLLECTION_ERROR。
- PARSING_ERROR。
- ANALYSIS_ERROR。
- STORAGE_ERROR。
- RESOURCE_ERROR。
- AUDIT_ERROR。
- INTERNAL_ERROR。

### 29.2 错误结构

```json
{
  "error": {
    "code": "JVM_NOT_ACCESSIBLE",
    "category": "JVM_CONNECTION_ERROR",
    "message": "Target JVM is not accessible",
    "retryable": false,
    "correlation_id": "correlation-id"
  }
}
```

### 29.3 诊断模式

支持：

```bash
jpa --verbose
jpa --debug
jpa doctor
```

Debug 输出不得暴露密码、令牌和敏感业务数据。

### 29.4 错误恢复

支持：

- 重试。
- 重新连接。
- 任务查询。
- 数据校验。
- 部分结果恢复。
- 人工处理建议。

不应对所有错误统一执行自动重试。

---

## 30. CLI 性能与资源控制

### 30.1 资源限制

支持：

- CPU Budget。
- Memory Budget。
- Disk Budget。
- Network Budget。
- Worker Count。
- Task Concurrency。
- Output Limit。
- Timeout。

### 30.2 并发执行

允许多个独立分析任务并发执行。

但必须防止：

- 同一 JVM 的冲突操作。
- 多个 Heap Dump 并发执行。
- 多个高内存 HPROF 分析任务。
- 磁盘资源耗尽。
- 输出管道阻塞。

### 30.3 大型文件

对于 HPROF、JFR 和大型 Profile：

- 使用流式读取。
- 使用内存映射时控制映射范围。
- 避免一次性加载全部数据。
- 支持中断。
- 支持临时文件清理。
- 支持资源预算。

### 30.4 输出背压

对于 NDJSON 实时输出，应支持有界缓冲。

当输出端消费速度不足时，应明确采用阻塞、降采样或停止策略，不能无限制堆积事件。

---

## 31. Shell 集成

### 31.1 Shell 补全

支持：

- Bash。
- Zsh。
- Fish。
- PowerShell。

### 31.2 命令帮助

支持：

```bash
jpa --help
jpa profile --help
jpa memory dump --help
```

### 31.3 环境变量

建议统一前缀：

```text
JPA_HOME
JPA_CONFIG
JPA_DATABASE
JPA_OUTPUT_FORMAT
JPA_LOG_LEVEL
JPA_NO_COLOR
JPA_NO_INTERACTIVE
JPA_FORCE_UTF8_CONSOLE
```

敏感凭据变量必须避免写入日志和错误输出。

`JPA_FORCE_UTF8_CONSOLE` 只影响 Windows 控制台**显示**码页，取值 `1` / `true` / `yes` 视为开启，缺省关闭。三条不可让渡的边界：

- 任何取值都**不改变 stdout 的字节内容**——机器输出恒为 UTF-8，开启它不会让 `--json` 多一个字节，也不会替代 `--out`。
- stdout 被重定向时不切换；本变量只是「终端在、但探测失败」时的逃生口。
- 切换失败静默降级，不改退出码、不额外写 stderr，避免污染以字节比对为准的输出对齐用例。

### 31.4 管道组合

支持：

```bash
jpa jvm list --format json
```

```bash
jpa cpu top --input ./profile --format json
```

输出应能够被 jq 等常用工具处理。

### 31.5 管道安全

当 stdout 被管道提前关闭时，应正确处理 Broken Pipe。

不应将终端进度信息混入 JSON 或 CSV 数据流。

---

## 32. 工程目录结构

建议工程组织：

```text
jpa-cli/
├── Cargo.toml
└── crates/
    ├── cli-app/
    │   └── src/
    │       ├── main.rs
    │       ├── app.rs
    │       └── lifecycle.rs
    │
    ├── cli-command/
    │   └── src/
    │       ├── parser.rs
    │       ├── router.rs
    │       ├── commands/
    │       │   ├── jvm.rs
    │       │   ├── monitor.rs
    │       │   ├── profile.rs
    │       │   ├── cpu.rs
    │       │   ├── memory.rs
    │       │   ├── gc.rs
    │       │   ├── thread.rs
    │       │   ├── lock.rs
    │       │   ├── method.rs
    │       │   ├── trace.rs
    │       │   ├── diagnostic.rs
    │       │   ├── analyze.rs
    │       │   ├── investigate.rs
    │       │   ├── task.rs
    │       │   ├── report.rs
    │       │   └── audit.rs
    │       └── validation/
    │
    ├── cli-output/
    │   └── src/
    │       ├── table.rs
    │       ├── json.rs
    │       ├── jsonl.rs
    │       ├── csv.rs
    │       └── error.rs
    │
    ├── cli-config/
    │   └── src/
    │       ├── config.rs
    │       ├── loader.rs
    │       └── validation.rs
    │
    ├── application/
    ├── domain/
    ├── analysis-core/
    ├── runtime-adapters/
    ├── infrastructure/
    └── shared/
```

### 32.1 共享模块

CLI 必须尽可能复用桌面应用共享模块。

不应复制：

- 领域模型。
- 分析算法。
- JVM 身份解析。
- 安全策略。
- 审计模型。
- 任务状态机。
- 数据访问规则。

---

## 33. 测试与质量保障

### 33.1 命令测试

覆盖：

- 命令解析。
- 参数校验。
- 默认值。
- 环境变量。
- 配置覆盖。
- 子命令路由。
- Help 输出。
- Shell 补全。

### 33.2 输出测试

覆盖：

- Table。
- JSON。
- JSONL。
- CSV。
- YAML。
- stdout/stderr 分离。
- 退出码。
- Broken Pipe。
- 大型输出。

### 33.3 自动化测试

覆盖：

- 非交互模式。
- CI/CD 执行。
- 后台任务。
- 任务取消。
- 任务等待。
- 超时。
- 重试。
- 进程中断恢复。

### 33.4 安全测试

覆盖：

- 权限不足。
- 授权缺失。
- 审批缺失。
- 目标 JVM 身份变化。
- 高风险操作拦截。
- 参数注入。
- Shell 注入。
- 敏感参数脱敏。
- 审计写入失败。
- 数据导出权限。

### 33.5 性能测试

覆盖：

- 大型 HPROF 分析。
- 大型 JFR 分析。
- 大规模 Trace 查询。
- 多任务并发。
- JSONL 持续输出。
- 大型文件导出。
- 内存峰值控制。

### 33.6 跨平台测试

验证：

- Windows。
- macOS。
- Linux。

重点检查：

- JVM 进程发现。
- Attach 权限。
- 文件路径。
- 信号处理。
- 进程生命周期。
- Shell 差异。
- 终端编码。

---

## 34. 版本演进

### V1.0

- 基础命令框架。
- JVM 管理。
- 监控。
- CPU Profiling。
- Memory 分析。
- GC 分析。
- Thread 和 Lock 分析。
- Method 分析。
- Trace 分析。
- 在线诊断。
- 离线分析。
- 任务管理。
- 数据管理。
- 报告生成。
- JSON 输出。
- 基础安全和审计。

### V1.1

- JSONL 实时输出。
- Shell 补全。
- 高级任务恢复。
- 自动化诊断工作流。
- 性能差分命令。
- 高级数据查询。
- 跨快照时间轴：`jpa report timeline` 与 `--baseline` / `--second-file`。
- 一键装订：`jpa report generate`（只读已落盘产物，含 `presence` / `disclosures` 回执）。
- 症状自动嗅探：`--sniff-symptom` / `--sniff-input`，结论态上限 `POSSIBLE`。
- 观测面扩展旋钮：`--extra-pool-prefix` / `--extra-singleton-rule`（模式表可扩展，判定表不可扩展）。
- rc=17 的用户披露位置（§23.1.1）与 `jpa doctor` 退出码速查表。

### V1.2

- 多 JVM 联合诊断。
- 高级 Agent Skill 集成。
- CI/CD 插件能力。
- 远程任务执行。
- 批量报告生成。

### V2.0

- 分布式任务管理。
- 集中式诊断控制。
- 大规模自动化诊断。
- 多节点数据分析。
- 高级 Agent 编排。

---

## 35. 架构验收标准

1. CLI 必须与 Desktop 共享核心领域能力。
2. CLI 不得独立实现一套 JVM 采集业务。
3. 所有命令必须具有稳定参数契约。
4. 所有命令必须支持明确的帮助信息。
5. 主要命令必须支持 JSON 输出。
6. 长时间任务必须支持异步执行。
7. 任务必须支持状态查询。
8. 可取消任务必须支持协作式取消。
9. CLI 必须支持非交互执行。
10. CLI 必须提供稳定退出码。
11. stdout 与 stderr 必须正确分离。
12. 高风险操作必须经过安全控制。
13. 关键操作必须生成审计记录。
14. 大型分析数据必须支持流式处理。
15. CLI 不得通过任意 Shell 拼接方式执行 Agent 请求。
16. 原始输入文件必须受到保护。
17. 所有分析结果必须保留数据来源和质量信息。
18. 命令输出必须明确数值单位和状态语义。
19. CLI 必须支持 Windows、macOS 和 Linux。
20. 核心命令必须具备自动化测试。

---

## 36. 最终架构决策

1. CLI 采用 Rust 实现。
2. 命令解析采用 clap。
3. 异步运行时采用 Tokio。
4. CLI 作为独立应用入口，不作为独立业务引擎。
5. Desktop、CLI 和 Agent Runtime 共享 Application Service、Domain 和 Analysis Engine。
6. 采用统一的一级业务命令体系。
7. 采用 JSON 作为主要机器可读输出格式。
8. 支持 JSONL 作为持续事件输出格式。
9. 统一 stdout、stderr 和退出码规范。
10. 长时间操作采用持久化后台任务。
11. 所有高风险操作必须经过安全策略和授权检查。
12. 所有关键操作必须接受审计。
13. 大型文件分析必须支持流式处理和资源预算。
14. Agent Skill 应调用受控 Application Capability，不应获得任意 Shell 执行能力。
15. CLI 必须能够独立用于 Shell、CI/CD 和自动化诊断。
16. 产品正式品牌确定后，统一调整命令名称和环境变量前缀。

**规范结论：JPA-06-002 建立统一、可组合、可自动化、机器可读且安全可控的 JVM 性能分析 CLI 架构。通过共享 Application Service、Domain 和 Analysis Engine，使 CLI 成为 Desktop 和 Agent Skill 之外的标准能力入口，支持开发诊断、生产运维、自动化测试和持续性能回归。**