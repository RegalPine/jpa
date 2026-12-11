# JPA-06-003 Agent Skill 架构规范

**文档编号**：JPA-06-003  
**文档名称**：Agent Skill 架构规范  
**所属系列**：JPA-06 应用架构  
**版本**：V1.0  
**状态**：初稿  
**适用产品**：Java/JVM 性能分析与运行时诊断平台  
**技术基线**：Rust、CLI、egui/eframe、SQLite、Tokio

---

## 1. 概述

### 1.1 编写目的

本文档定义 Java/JVM 性能分析平台的 Agent Skill 架构，规范如何将平台的性能分析、运行时诊断、根因分析和报告能力封装为 Agent 可以理解、发现、调用和组合的标准化能力。

通过 Agent Skill，外部 Agent 能够在用户授权的范围内使用平台能力完成：

- JVM 运行环境检查。
- JVM 性能数据采集与分析。
- CPU Profile 分析。
- 内存与 Heap Dump 分析。
- GC 日志分析。
- 线程与锁竞争分析。
- 方法性能分析。
- Trace 与 Span 分析。
- JVM 内部事件分析。
- 性能异常检测。
- 跨域性能根因分析。
- 性能测试结果分析与回归比较。
- 诊断报告生成。

Agent Skill 不负责重新实现上述分析算法，而是通过标准化能力契约调用 Rust 核心分析引擎和应用服务。

### 1.2 架构定位

Agent Skill 是平台面向智能体生态提供的能力接口层。

其在产品架构中的位置如下：

```mermaid
flowchart TB
    A[External Agent] --> B[Agent Skill]
    B --> C[Skill Capability Router]
    C --> D[Application Service]
    D --> E[Domain Services]
    D --> F[Analysis Engine]
    D --> G[Runtime Adapters]
    D --> H[Data Access]
    D --> I[Security and Audit]

    F --> J[CPU Analysis]
    F --> K[Memory Analysis]
    F --> L[GC Analysis]
    F --> M[Thread and Lock Analysis]
    F --> N[Trace Analysis]
    F --> O[Root Cause Analysis]
```

Agent Skill 不直接访问 SQLite、原始采集文件或 JVM Attach 接口。

所有操作必须经过应用服务、安全授权和审计体系。

### 1.3 设计目标

| 目标 | 说明 |
|---|---|
| Agent 可发现 | 能够被外部 Agent 识别和理解 |
| 能力可组合 | 支持多个分析能力按任务组合 |
| 契约标准化 | 输入、输出、错误和权限具有统一规范 |
| 分析可解释 | 输出结论必须包含证据和数据质量信息 |
| 安全可控 | 高风险操作需要明确授权 |
| 执行可追踪 | 每次调用具有任务 ID 和审计记录 |
| 结果可复用 | 分析结果能够保存、查询和比较 |
| 版本可管理 | Skill 与底层能力具有独立版本机制 |
| 多 Agent 兼容 | 不绑定特定 Agent 框架或模型供应商 |

### 1.4 非目标

本规范不负责：

1. 实现大语言模型推理引擎。
2. 构建独立的 Agent 编排平台。
3. 规定某一模型供应商的专有协议。
4. 将所有 CLI 命令直接暴露给 Agent。
5. 允许 Agent 绕过用户授权执行 JVM 操作。
6. 允许 Agent 直接修改核心分析数据。
7. 使用 LLM 代替确定性分析算法。
8. 将 Agent 推理结果直接认定为已证实的性能根因。

---

## 2. 核心架构原则

### 2.1 分析能力与智能编排分离

平台必须区分两个层次：

**确定性分析层**

负责：

- 数据解析。
- 指标计算。
- Profile 聚合。
- 对象图构建。
- GC 统计。
- 线程状态分析。
- 锁竞争分析。
- Trace 关联。
- 异常检测。
- 根因证据计算。

**Agent 智能层**

负责：

- 理解用户意图。
- 选择分析能力。
- 制定诊断计划。
- 组织多步骤任务。
- 解释分析结果。
- 识别证据缺口。
- 提出进一步验证建议。
- 生成面向用户的分析报告。

Agent 可以提出假设，但不能自行伪造分析结果。

### 2.2 统一能力入口

Agent Skill 不应直接包装每个 Rust 内部函数。

所有能力统一通过 Application Service 暴露。

```text
Agent
  |
  v
Skill Interface
  |
  v
Capability Router
  |
  v
Application Service
  |
  +-- Domain Service
  |
  +-- Analysis Engine
  |
  +-- Runtime Adapter
  |
  +-- Data Repository
  |
  +-- Security Service
  |
  +-- Audit Service
```

该设计保证 Agent、CLI 和 Desktop 使用一致的业务规则。

### 2.3 证据优先

所有分析结果应尽可能包含：

- Finding ID。
- Evidence ID。
- 数据来源。
- 采集时间。
- 分析时间。
- 数据精度。
- 统计范围。
- 关联依据。
- 数据质量。
- 置信度。
- 分析限制。

Agent 不得将缺乏证据的推测包装成确定性结论。

### 2.4 最小权限

Skill 只能获得执行当前任务所必需的能力。

例如：

- 离线 GC 日志分析不需要 JVM Attach 权限。
- Heap Dump 分析不需要动态方法追踪权限。
- CPU Profile 文件分析不需要生产 JVM 控制权限。
- 在线线程诊断需要相应的目标 JVM 访问授权。
- 动态字节码增强需要额外授权和风险确认。

### 2.5 操作可审计

每次 Skill 调用必须能够追踪：

- 调用主体。
- Skill 身份。
- 能力名称。
- 输入摘要。
- 目标 JVM 或数据集。
- 授权上下文。
- 执行时间。
- 执行状态。
- 资源消耗。
- 输出引用。
- 错误信息。

敏感内容应按安全策略脱敏，不得为了审计而无差别保存全部原始数据。

---

## 3. Agent Skill 能力模型

### 3.1 能力分类

Skill 能力按照业务用途分为八类。

| 能力类别 | 能力范围 |
|---|---|
| Environment | JVM 环境发现与检查 |
| Observation | 性能指标与运行状态观察 |
| Profiling | CPU、Wall-clock、内存分配等 Profile 分析 |
| Diagnosis | 线程、锁、内存、GC 等诊断 |
| Analysis | 方法、Trace、JVM 内部机制分析 |
| Investigation | 跨域异常与根因调查 |
| Testing | 性能测试和回归分析 |
| Reporting | 结果解释、比较与报告生成 |

这些分类是 Skill 能力分类，不是新增 PFM 业务能力域。

### 3.2 能力清单

#### 3.2.1 环境检查

| Capability ID | 名称 | 说明 |
|---|---|---|
| environment.inspect | 环境检查 | 检查本机运行环境 |
| jvm.discover | JVM 发现 | 发现可访问的 JVM |
| jvm.inspect | JVM 信息检查 | 检查 JVM 基本信息 |
| jvm.compatibility | JVM 兼容性检查 | 判断目标 JVM 的采集能力 |

#### 3.2.2 性能观察

| Capability ID | 名称 | 说明 |
|---|---|---|
| monitor.snapshot | 性能快照 | 获取当前性能指标 |
| monitor.history | 历史指标查询 | 查询历史指标 |
| monitor.compare | 指标比较 | 比较两个时间窗口 |
| monitor.trend | 趋势分析 | 分析指标变化趋势 |

#### 3.2.3 Profile 分析

| Capability ID | 名称 | 说明 |
|---|---|---|
| profile.inspect | Profile 信息检查 | 检查 Profile 文件或会话 |
| profile.cpu | CPU Profile 分析 | 分析 CPU 样本和调用栈 |
| profile.wall | Wall-clock Profile 分析 | 分析等待和执行时间分布 |
| profile.allocation | 分配 Profile 分析 | 分析对象分配行为 |
| profile.lock | 锁 Profile 分析 | 分析锁等待样本 |
| profile.compare | Profile 差分分析 | 比较两个 Profile |

#### 3.2.4 运行时诊断

| Capability ID | 名称 | 说明 |
|---|---|---|
| diagnostic.thread | 线程诊断 | 分析线程状态 |
| diagnostic.lock | 锁竞争诊断 | 分析锁竞争 |
| diagnostic.memory | 内存诊断 | 分析内存状态 |
| diagnostic.gc | GC 诊断 | 分析 GC 行为 |
| diagnostic.method | 方法追踪诊断 | 分析方法执行行为 |
| diagnostic.jvm | JVM 内部诊断 | 分析 JVM 内部事件 |

#### 3.2.5 深度分析

| Capability ID | 名称 | 说明 |
|---|---|---|
| analysis.method | 方法性能分析 | 分析方法调用和耗时 |
| analysis.trace | Trace 分析 | 分析分布式调用链 |
| analysis.memory | 对象图分析 | 分析对象引用和支配关系 |
| analysis.gc | GC 分析 | 分析 GC 事件和影响 |
| analysis.exception | 异常检测 | 检测性能异常 |
| analysis.root_cause | 根因分析 | 生成跨域根因候选 |

#### 3.2.6 调查与测试

| Capability ID | 名称 | 说明 |
|---|---|---|
| investigation.create | 创建调查 | 创建性能问题调查 |
| investigation.extend | 扩展调查 | 增加分析证据 |
| investigation.verify | 验证假设 | 执行验证步骤 |
| test.inspect | 测试结果分析 | 分析测试结果 |
| test.compare | 测试回归比较 | 比较多个测试运行 |

#### 3.2.7 报告

| Capability ID | 名称 | 说明 |
|---|---|---|
| report.generate | 生成报告 | 根据分析结果生成报告 |
| report.export | 导出报告 | 导出指定格式 |
| report.inspect | 查询报告 | 查询已有报告 |

### 3.3 能力分层

能力按照操作风险分为五级。

| 级别 | 名称 | 典型操作 | 授权要求 |
|---|---|---|---|
| L0 | 只读静态 | 查看已有报告和分析结果 | 数据访问权限 |
| L1 | 离线分析 | 分析本地文件和数据集 | 文件访问授权 |
| L2 | 在线只读 | 查询 JVM 指标、线程状态 | 目标访问授权 |
| L3 | 在线采集 | 启动 Profile、采集 Dump | 明确采集授权 |
| L4 | 运行时干预 | 动态增强、运行时控制 | 强制显式审批 |

能力等级表示风险，不代表所有操作都必须按照等级递增执行。

---

## 4. Skill 定义规范

### 4.1 Skill 基本结构

每个 Skill 应具有独立的定义文件。

建议目录：

```text
skills/
  jvm-inspection/
    SKILL.md
    manifest.yaml
    examples/
    references/

  cpu-analysis/
    SKILL.md
    manifest.yaml
    examples/
    references/

  memory-analysis/
    SKILL.md
    manifest.yaml
    examples/
    references/

  gc-analysis/
    SKILL.md
    manifest.yaml
    examples/
    references/

  thread-diagnosis/
    SKILL.md
    manifest.yaml
    examples/
    references/

  root-cause-investigation/
    SKILL.md
    manifest.yaml
    examples/
    references/

  performance-report/
    SKILL.md
    manifest.yaml
    examples/
    references/
```

Skill 目录结构应兼容常见 Agent Skill 生态的渐进式上下文加载方式。

具体 Agent 平台的发现规则和元数据格式应由对应适配器处理，不应将核心领域模型绑定到单一格式。

### 4.2 manifest.yaml

每个 Skill 必须提供机器可读的元数据。

示例：

```yaml
skill:
  id: jpa.cpu-analysis
  name: JVM CPU Analysis
  version: 1.0.0
  description: Analyze JVM CPU utilization and CPU profiling data.

  category: profiling

  compatibility:
    product:
      min_version: 1.0.0

  capabilities:
    - profile.inspect
    - profile.cpu
    - profile.compare

  permissions:
    - dataset.read
    - analysis.execute

  risk_level: L1

  inputs:
    - name: dataset_id
      type: string
      required: true

  outputs:
    - name: analysis_result
      type: analysis_result

  execution:
    mode: request_response
    timeout_seconds: 120

  resources:
    max_memory_mb: 1024
    max_cpu_percent: 50

  audit:
    enabled: true
```

以上字段是产品内部 Skill 元数据模型。

实际导出到外部 Agent 平台时，必须经过格式适配，不应假设所有 Agent 平台都支持相同字段。

### 4.3 SKILL.md

SKILL.md 用于描述 Agent 如何使用该能力。

建议结构：

```markdown
---
name: cpu-analysis
description: Analyze JVM CPU profiling data and identify hot methods.
---

# CPU Analysis

## Purpose

Analyze CPU profiling data and explain CPU hotspots.

## Preconditions

- A valid JVM profile or dataset is available.
- The caller has permission to read the dataset.

## Workflow

1. Inspect the profile metadata.
2. Validate the profile type.
3. Check sampling quality.
4. Analyze hot methods and call stacks.
5. Identify significant differences.
6. Return findings with evidence.

## Constraints

- Do not interpret sample count as exact invocation count.
- Do not treat wall-clock samples as CPU samples.
- Do not infer a root cause from a hotspot alone.

## Output

Return:
- Profile summary
- Hot methods
- Call tree
- Sampling quality
- Evidence references
- Analysis limitations
```

### 4.4 Skill 与 Capability 的关系

一个 Skill 可以封装一个或多个 Capability。

例如：

```text
cpu-analysis
  |
  +-- profile.inspect
  |
  +-- profile.cpu
  |
  +-- profile.compare
  |
  +-- analysis.method
```

一个 Capability 可以被多个 Skill 使用。

例如：

```text
analysis.root_cause
  |
  +-- root-cause-investigation
  |
  +-- performance-regression
  |
  +-- production-incident-analysis
```

Skill 是面向 Agent 的任务说明和工作流封装。

Capability 是平台可执行的原子业务能力。

二者不能混为一谈。

---

## 5. Skill 执行架构

### 5.1 执行组件

Skill 执行系统由以下组件构成：

| 组件 | 职责 |
|---|---|
| Skill Registry | Skill 注册与发现 |
| Skill Loader | 加载 Skill 定义 |
| Skill Validator | 验证 Skill 完整性 |
| Capability Router | 能力路由 |
| Input Validator | 参数校验 |
| Permission Resolver | 权限解析 |
| Execution Planner | 执行计划生成 |
| Task Executor | 任务执行 |
| Result Normalizer | 结果规范化 |
| Evidence Resolver | 证据引用解析 |
| Audit Recorder | 审计记录 |
| Skill Exporter | 导出 Agent Skill 包 |

### 5.2 执行流程

```mermaid
sequenceDiagram
    participant A as Agent
    participant S as Skill Interface
    participant R as Capability Router
    participant P as Permission Service
    participant E as Application Service
    participant D as Analysis Engine
    participant U as Audit Service

    A->>S: Invoke Skill
    S->>S: Validate Skill
    S->>R: Resolve Capability
    R->>R: Validate Input
    R->>P: Check Permission
    P-->>R: Authorization Result
    R->>U: Record Invocation
    R->>E: Execute Application Service
    E->>D: Run Analysis
    D-->>E: Analysis Result
    E-->>R: Application Result
    R->>U: Record Completion
    R-->>S: Normalized Result
    S-->>A: Return Result
```

### 5.3 执行模式

必须支持以下执行模式：

| 模式 | 说明 | 适用场景 |
|---|---|---|
| Request/Response | 同步请求和响应 | 简单查询和快速分析 |
| Async Task | 异步任务 | 大文件分析和复杂诊断 |
| Workflow | 多步骤工作流 | 综合性能调查 |
| Streaming | 流式输出 | 长时间任务状态和进度 |
| Interactive Approval | 交互式审批 | 高风险诊断 |

同步调用不得无限等待。

超出同步执行时间预算时，应返回任务标识，并允许查询任务状态。

### 5.4 任务生命周期

统一任务状态：

```text
CREATED
  |
  v
VALIDATING
  |
  v
AUTHORIZING
  |
  v
QUEUED
  |
  v
RUNNING
  |
  +------> WAITING_APPROVAL
  |
  +------> COMPLETED
  |
  +------> FAILED
  |
  +------> CANCELLED
  |
  +------> TIMED_OUT
```

任务状态必须具有明确的转换条件。

不得允许 Agent 通过重复请求绕过审批状态。

### 5.5 幂等性

对只读分析请求，应尽可能提供幂等执行语义。

对可能产生运行时影响的采集操作，必须使用唯一任务标识或幂等键。

重复请求的处理策略：

- 查询请求：允许重复执行。
- 离线分析：允许复用相同输入和分析配置的已有结果。
- 在线采集：检查是否存在相同目标和参数的活动任务。
- 动态增强：不得因重试而重复安装增强逻辑。
- Dump 采集：不得无条件重复触发高资源消耗操作。

---

## 6. Capability Contract

### 6.1 基本契约

每个 Capability 必须定义：

1. Capability ID。
2. 版本。
3. 功能说明。
4. 输入 Schema。
5. 输出 Schema。
6. 前置条件。
7. 权限要求。
8. 风险等级。
9. 超时策略。
10. 资源预算。
11. 错误类型。
12. 审计策略。

### 6.2 输入模型

统一输入模型：

```json
{
  "request_id": "req-001",
  "capability": "profile.cpu",
  "capability_version": "1.0",
  "context": {
    "dataset_id": "dataset-001",
    "jvm_instance_id": null
  },
  "parameters": {
    "top_n": 30,
    "aggregation": "method"
  },
  "execution": {
    "timeout_seconds": 120,
    "priority": "normal"
  }
}
```

要求：

- request_id 必须唯一。
- capability 必须是已注册能力。
- context 用于指定目标上下文。
- parameters 只能包含已声明参数。
- execution 不得覆盖平台强制安全限制。
- Agent 不得通过参数自行提高资源预算上限。

### 6.3 输出模型

统一输出模型：

```json
{
  "request_id": "req-001",
  "task_id": "task-001",
  "status": "COMPLETED",
  "result": {
    "result_id": "result-001",
    "result_type": "cpu_profile_analysis",
    "summary": "CPU samples are concentrated in several methods.",
    "findings": [],
    "evidence_refs": [],
    "quality": {
      "status": "ACCEPTABLE",
      "limitations": []
    }
  },
  "execution": {
    "started_at": "2026-11-22T10:00:00Z",
    "completed_at": "2026-11-22T10:00:08Z",
    "duration_ms": 8000
  }
}
```

### 6.4 结果状态

| 状态 | 含义 |
|---|---|
| COMPLETED | 正常完成 |
| PARTIAL | 部分完成 |
| NEEDS_APPROVAL | 需要审批 |
| REJECTED | 请求被拒绝 |
| FAILED | 执行失败 |
| CANCELLED | 已取消 |
| TIMED_OUT | 超时 |
| INCONCLUSIVE | 分析结果不确定 |

PARTIAL 与 INCONCLUSIVE 必须区分：

- PARTIAL 表示执行或输入数据不完整。
- INCONCLUSIVE 表示分析已执行，但证据不足以得出可靠结论。

### 6.5 证据引用

Agent 输出的证据必须引用平台生成的 Evidence ID。

例如：

```json
{
  "evidence_id": "evidence-001",
  "type": "cpu_profile_hot_method",
  "source": {
    "dataset_id": "dataset-001",
    "recording_id": "recording-001"
  },
  "method": {
    "class_name": "com.example.OrderService",
    "method_name": "calculate",
    "descriptor": "()V"
  },
  "metric": {
    "name": "sample_weight",
    "value": 1250,
    "unit": "samples"
  },
  "quality": {
    "status": "VALID",
    "precision": "STATISTICAL"
  }
}
```

示例数据仅说明契约结构，不代表实际分析结果。

Agent 不得自行创建伪造的 Evidence ID，也不得修改已有证据的原始值。

---

## 7. 标准 Skill 工作流

### 7.1 JVM 性能问题调查

推荐工作流：

```mermaid
flowchart TD
    A[Receive User Question] --> B[Understand Target and Symptom]
    B --> C[Discover JVM]
    C --> D[Inspect Environment]
    D --> E[Collect Existing Evidence]
    E --> F[Detect Anomalies]
    F --> G[Select Analysis Capabilities]
    G --> H[Run Domain Analysis]
    H --> I[Correlate Evidence]
    I --> J[Root Cause Analysis]
    J --> K{Evidence Sufficient?}
    K -->|Yes| L[Generate Report]
    K -->|No| M[Propose Verification]
    M --> N{Needs Approval?}
    N -->|Yes| O[Request Approval]
    N -->|No| H
    O --> P[Execute Approved Diagnostic]
    P --> H
```

### 7.2 CPU 问题调查

步骤：

1. 确认目标 JVM。
2. 检查 CPU 使用率和可用 CPU 容量。
3. 检查是否存在 CPU 资源限制。
4. 检查是否有可用 Profile。
5. 验证 Profile 类型。
6. 分析热点方法和调用栈。
7. 结合线程状态和 Trace 分析。
8. 评估异常方法的影响范围。
9. 形成根因候选。
10. 输出证据和验证建议。

必须区分：

- CPU Usage。
- Process CPU Time。
- Thread CPU Time。
- CPU Profile。
- Wall-clock Profile。
- CPU Sample。
- Sample Weight。

### 7.3 内存问题调查

步骤：

1. 获取 Heap 和非 Heap 指标。
2. 检查内存趋势。
3. 分析 GC 行为。
4. 检查类加载和 Metaspace。
5. 判断是否有 Heap Dump。
6. 分析对象数量和 Shallow Size。
7. 分析 Dominator Tree。
8. 检查 GC Root 引用链。
9. 形成泄漏候选。
10. 提供验证建议。

限制：

- Heap Dump 是时间点快照。
- Retained Size 不等于实际可立即释放的内存量。
- 大对象不必然是内存泄漏。
- 单次 Heap Dump 不能直接证明对象持续增长。
- 缺少历史分配数据时，不能虚构对象分配调用栈。

### 7.4 GC 问题调查

步骤：

1. 解析 GC 日志和 JFR 事件。
2. 统计 GC 频率。
3. 分析 Pause Time。
4. 分析吞吐量。
5. 分析堆占用变化。
6. 检查分配速率。
7. 检查晋升和老年代增长。
8. 关联请求延迟和 Trace。
9. 识别 GC 相关异常。
10. 输出证据和限制。

不得因为 GC Pause 与请求延迟同时上升，就直接认定 GC 是请求延迟的根因。

### 7.5 线程和锁问题调查

步骤：

1. 获取线程快照。
2. 统计线程状态。
3. 检查长时间等待线程。
4. 检查 Monitor 和显式锁竞争。
5. 分析锁等待时间。
6. 检查线程池队列。
7. 关联方法调用和 Trace。
8. 检查死锁证据。
9. 识别线程饥饿候选。
10. 输出调查结果。

必须区分 RUNNABLE、BLOCKED、WAITING 和 TIMED_WAITING。

不能根据单次 Thread Dump 将长期阻塞作为已证实结论。

### 7.6 跨域根因调查

跨域调查应优先使用已有数据。

建议顺序：

1. 查询异常和指标。
2. 查询相关 Profile。
3. 查询 Trace。
4. 查询 GC 和 JVM 事件。
5. 查询线程和锁事件。
6. 查询内存分析结果。
7. 构建证据关联图。
8. 评估根因候选。
9. 判断是否需要进一步采集。
10. 形成诊断报告。

Agent 应优先复用现有数据，避免不必要的在线采集。

---

## 8. Agent 与平台交互协议

### 8.1 协议设计

Agent Skill 不应绑定某个特定协议。

平台内部定义统一 Capability Contract，并提供不同的协议适配器。

建议支持：

- CLI Adapter。
- MCP Adapter。
- HTTP API Adapter。
- Agent Skill Package Adapter。
- Future Agent Runtime Adapter。

MCP 是一种可选能力接入方式，不是 Agent Skill 的定义本身。

### 8.2 协议适配架构

```mermaid
flowchart TB
    A[External Agent]
    A --> B[Skill Package]
    A --> C[MCP Client]
    A --> D[HTTP Client]
    A --> E[CLI Invocation]

    B --> F[Skill Adapter]
    C --> G[MCP Adapter]
    D --> H[HTTP Adapter]
    E --> I[CLI Adapter]

    F --> J[Unified Capability Contract]
    G --> J
    H --> J
    I --> J

    J --> K[Application Service]
    K --> L[Analysis Engine]
```

### 8.3 MCP 工具映射

建议提供以下 MCP 工具分类：

| 工具 | 职责 |
|---|---|
| jvm_discover | 发现 JVM |
| jvm_inspect | 检查 JVM |
| performance_snapshot | 获取性能快照 |
| profile_analyze | 分析 Profile |
| memory_analyze | 分析内存数据 |
| gc_analyze | 分析 GC |
| thread_analyze | 分析线程 |
| lock_analyze | 分析锁竞争 |
| trace_analyze | 分析 Trace |
| anomaly_detect | 检测异常 |
| root_cause_analyze | 根因分析 |
| diagnostic_start | 启动诊断 |
| diagnostic_status | 查询诊断状态 |
| diagnostic_cancel | 取消诊断 |
| report_generate | 生成报告 |

工具映射应以 Capability Contract 为基础，不应直接暴露 Rust 内部模块。

### 8.4 MCP 资源映射

可将以下对象暴露为只读资源：

- JVM 实例摘要。
- 数据集摘要。
- Profile 元数据。
- 分析结果。
- Finding。
- Evidence。
- 诊断报告。
- 任务状态。

原始 Heap Dump、线程转储、JFR 文件等大文件不应默认通过文本资源完整返回。

应使用受控文件引用、分页读取和专门的数据访问能力。

### 8.5 协议一致性

不同适配器必须遵守统一语义：

- 同一个 Capability ID。
- 相同输入校验。
- 相同权限要求。
- 相同执行风险等级。
- 相同结果模型。
- 相同审计要求。
- 相同取消语义。
- 相同错误分类。

不得出现 CLI 可以执行但 MCP 绕过审批的情况。

---

## 9. Agent Skill 安全架构

### 9.1 安全边界

Agent Skill 必须运行在平台安全体系内。

安全控制包括：

- 用户身份验证。
- Agent 身份识别。
- Capability 授权。
- JVM 目标授权。
- 数据集访问控制。
- 资源限制。
- 操作审批。
- 操作审计。
- 输出脱敏。

### 9.2 权限模型

建议定义以下权限：

| 权限 | 说明 |
|---|---|
| jvm.discover | 发现 JVM |
| jvm.read | 读取 JVM 信息 |
| metrics.read | 读取性能指标 |
| dataset.read | 读取数据集 |
| profile.analyze | 分析 Profile |
| dump.read | 读取 Dump |
| diagnostic.execute | 执行诊断 |
| profile.start | 启动 Profile |
| dump.create | 创建 Dump |
| instrumentation.install | 安装动态增强 |
| report.create | 创建报告 |
| report.export | 导出报告 |

权限应支持：

- 用户级授权。
- Agent 身份授权。
- 目标 JVM 范围授权。
- 数据集范围授权。
- 操作类型授权。
- 时间范围授权。
- 临时授权。
- 授权撤销。

### 9.3 高风险操作审批

以下操作默认需要显式审批：

- CPU 高开销 Profile。
- Heap Dump。
- 高密度对象分配追踪。
- 动态方法追踪。
- JVMTI Agent 安装。
- 字节码增强。
- 运行时控制操作。

审批信息必须包含：

- 目标 JVM。
- 操作目的。
- 预计持续时间。
- 预计资源开销。
- 采集数据类型。
- 潜在影响。
- 停止条件。
- 数据保存策略。

Agent 不得将自然语言中的模糊表达视为高风险操作授权。

### 9.4 提示注入防护

平台可能分析来自外部的数据：

- 日志。
- 方法名。
- 类名。
- Span Attributes。
- 异常消息。
- 文件元数据。
- 线程名称。
- 用户自定义标签。

这些数据可能包含类似 Agent 指令的文本。

必须遵守：

1. 所有分析数据均视为不可信数据。
2. 数据内容不得改变系统权限。
3. 数据内容不得触发额外工具调用。
4. 数据内容不得覆盖 Skill 规则。
5. 工具输出不得被当作系统指令。
6. 文件内容不得自动执行。
7. 外部数据不得改变诊断授权范围。

### 9.5 数据隐私

应重点保护：

- JVM 参数中的密码和 Token。
- 环境变量。
- URL Query。
- HTTP Header。
- Trace Baggage。
- 用户标识。
- 业务请求参数。
- SQL 参数。
- 堆对象中的敏感信息。

默认采用最小化采集。

报告生成时应执行敏感信息过滤。

Agent 不应默认获得完整 Heap Dump 或完整业务请求数据。

---

## 10. Agent 工作记忆与调查上下文

### 10.1 调查上下文

每次复杂调查应创建 Investigation Context。

建议包含：

```json
{
  "investigation_id": "investigation-001",
  "target": {
    "jvm_instance_id": "jvm-001"
  },
  "symptoms": [],
  "time_window": {},
  "environment": {},
  "hypotheses": [],
  "findings": [],
  "evidence_refs": [],
  "executed_capabilities": [],
  "pending_actions": [],
  "limitations": []
}
```

### 10.2 上下文管理原则

调查上下文必须：

- 可持久化。
- 可恢复。
- 可追溯。
- 可版本化。
- 可导出。
- 可删除。
- 可限制数据保留时间。

上下文不应只存在于 LLM 对话窗口。

### 10.3 假设管理

每个假设至少包含：

| 属性 | 说明 |
|---|---|
| hypothesis_id | 假设 ID |
| description | 假设说明 |
| status | 当前状态 |
| supporting_evidence | 支持证据 |
| refuting_evidence | 反证 |
| confidence | 置信度 |
| alternatives | 替代解释 |
| verification_plan | 验证计划 |

建议状态：

- PROPOSED。
- TESTING。
- SUPPORTED。
- REFUTED。
- INCONCLUSIVE。
- ABANDONED。

假设状态由证据评估决定，不能仅凭 Agent 自然语言判断。

### 10.4 上下文压缩

长时间调查可能产生大量证据。

平台应提供结构化上下文摘要：

- 目标环境摘要。
- 已执行操作。
- 已确认发现。
- 当前假设。
- 支持证据。
- 反证。
- 未解决问题。
- 下一步建议。

压缩上下文时必须保留证据引用和数据来源，不得只保留结论而丢失证据链。

---

## 11. Skill 组合与工作流

### 11.1 Skill 组合

复杂调查通过多个 Skill 组合完成。

例如：

```text
performance-investigation
  |
  +-- jvm-inspection
  |
  +-- performance-monitoring
  |
  +-- cpu-analysis
  |
  +-- gc-analysis
  |
  +-- thread-diagnosis
  |
  +-- trace-analysis
  |
  +-- root-cause-investigation
  |
  +-- performance-report
```

### 11.2 组合规则

Skill 组合必须：

1. 明确输入输出关系。
2. 维护统一调查上下文。
3. 复用已生成的数据集。
4. 避免重复采集。
5. 继承安全授权。
6. 记录每个子任务。
7. 支持部分失败。
8. 支持取消和恢复。

### 11.3 依赖关系

工作流必须定义：

- 前置依赖。
- 数据依赖。
- 授权依赖。
- 资源依赖。
- 执行顺序。
- 超时策略。
- 失败处理策略。

### 11.4 并行执行

无依赖的离线分析任务可以并行执行。

例如：

```mermaid
flowchart TD
    A[Load Dataset] --> B[CPU Analysis]
    A --> C[GC Analysis]
    A --> D[Thread Analysis]
    A --> E[Trace Analysis]

    B --> F[Evidence Correlation]
    C --> F
    D --> F
    E --> F

    F --> G[Root Cause Analysis]
    G --> H[Report]
```

并行任务必须共享统一资源预算。

不得因为 Agent 发起多个并行任务而突破平台整体资源限制。

---

## 12. Rust 技术实现架构

### 12.1 模块结构

建议在 Rust Workspace 中建立独立 Agent Skill 模块。

```text
crates/
  jpa-domain/
  jpa-application/
  jpa-analysis/
  jpa-runtime/
  jpa-storage/
  jpa-security/
  jpa-audit/

  jpa-agent/
    skill-registry/
    skill-loader/
    skill-validator/
    capability-router/
    capability-contract/
    skill-executor/
    skill-context/
    skill-workflow/
    skill-exporter/

  jpa-adapters/
    adapter-cli/
    adapter-mcp/
    adapter-http/
    adapter-agent-skill/

  jpa-desktop/
```

### 12.2 模块职责

| 模块 | 职责 |
|---|---|
| skill-registry | Skill 注册与发现 |
| skill-loader | 加载 Skill |
| skill-validator | 验证元数据和定义 |
| capability-router | Capability 路由 |
| capability-contract | 输入输出契约 |
| skill-executor | 执行调度 |
| skill-context | 调查上下文管理 |
| skill-workflow | Skill 组合与工作流 |
| skill-exporter | Skill 包生成 |
| adapter-mcp | MCP 接入 |
| adapter-http | HTTP 接入 |
| adapter-cli | CLI 接入 |

### 12.3 核心接口

建议定义：

```rust
pub trait Capability: Send + Sync {
    fn descriptor(&self) -> CapabilityDescriptor;

    async fn execute(
        &self,
        context: ExecutionContext,
        input: CapabilityInput,
    ) -> Result<CapabilityOutput, CapabilityError>;
}
```

实际实现应根据所采用的 async trait 方案调整。

### 12.4 执行上下文

```rust
pub struct ExecutionContext {
    pub request_id: String,
    pub task_id: String,
    pub actor_id: String,
    pub agent_id: Option<String>,
    pub investigation_id: Option<String>,
    pub authorization: AuthorizationContext,
    pub resource_budget: ResourceBudget,
    pub cancellation: CancellationToken,
}
```

ExecutionContext 必须由可信的应用服务创建。

外部 Agent 只能提交必要的业务上下文，不能直接构造可信授权对象。

### 12.5 Capability 注册

能力注册应支持：

- 内置 Capability。
- 版本化 Capability。
- 按权限启用。
- 按产品版本启用。
- 能力健康检查。
- 能力依赖检查。
- 能力兼容性检查。

不建议在第一阶段支持任意第三方 Rust 动态插件。

---

## 13. 数据持久化

### 13.1 核心实体

建议持久化：

- SkillDefinition。
- SkillVersion。
- CapabilityDefinition。
- CapabilityExecution。
- SkillExecution。
- InvestigationContext。
- InvestigationHypothesis。
- InvestigationStep。
- SkillWorkflow。
- SkillApproval。
- SkillAuditEvent。

### 13.2 SQLite 表建议

| 表 | 用途 |
|---|---|
| skill_definition | Skill 基本信息 |
| skill_version | Skill 版本 |
| capability_definition | Capability 元数据 |
| capability_execution | 能力执行记录 |
| skill_execution | Skill 执行记录 |
| investigation_context | 调查上下文 |
| investigation_hypothesis | 调查假设 |
| investigation_step | 调查步骤 |
| skill_workflow | 工作流定义 |
| skill_approval | 审批记录 |
| skill_audit_event | Skill 审计事件 |

### 13.3 持久化原则

- 元数据存入 SQLite。
- 大型分析数据存入文件或列式存储。
- 结果与证据通过稳定 ID 引用。
- 任务记录与结果记录分离。
- Skill 版本不可被静默覆盖。
- 调查上下文变更应保留必要历史。
- 敏感数据按保留策略处理。

---

## 14. 错误处理

### 14.1 错误分类

| 错误代码 | 说明 |
|---|---|
| SKILL_NOT_FOUND | Skill 不存在 |
| SKILL_VERSION_UNSUPPORTED | Skill 版本不支持 |
| CAPABILITY_NOT_FOUND | 能力不存在 |
| CAPABILITY_DISABLED | 能力未启用 |
| INVALID_INPUT | 输入无效 |
| PERMISSION_DENIED | 权限不足 |
| APPROVAL_REQUIRED | 需要审批 |
| TARGET_UNAVAILABLE | 目标不可用 |
| JVM_UNSUPPORTED | JVM 不支持 |
| DATASET_NOT_FOUND | 数据集不存在 |
| DATA_INVALID | 数据无效 |
| RESOURCE_LIMIT_EXCEEDED | 资源超限 |
| EXECUTION_TIMEOUT | 执行超时 |
| EXECUTION_CANCELLED | 执行取消 |
| INTERNAL_ERROR | 内部错误 |

### 14.2 错误返回

错误信息应包含：

- error_code。
- message。
- request_id。
- task_id。
- retryable。
- details。
- remediation。

不得在错误消息中泄露密码、Token、环境变量或未经授权的原始数据。

### 14.3 重试

重试策略应由错误类型决定。

可以重试：

- 临时存储不可用。
- 临时目标连接失败。
- 短暂资源争用。

通常不应自动重试：

- 权限不足。
- 审批未通过。
- 参数无效。
- JVM 不兼容。
- 目标不存在。
- 已执行的高风险采集任务。

---

## 15. 性能与资源控制

### 15.1 资源预算

Skill 执行必须受到统一资源管理器约束。

限制维度：

- CPU 使用率。
- 内存使用量。
- 并发任务数量。
- 文件读取量。
- 数据集大小。
- Profile 样本数量。
- Heap Dump 分析规模。
- 执行时间。
- 临时磁盘空间。

### 15.2 并发控制

应支持：

- 全局并发上限。
- Agent 并发上限。
- 用户并发上限。
- JVM 目标并发上限。
- 单个调查并发上限。
- 高风险任务并发上限。

### 15.3 任务优先级

建议支持：

- CRITICAL。
- HIGH。
- NORMAL。
- LOW。

优先级不能绕过权限和安全审批。

### 15.4 长时间任务

对于 Heap Dump、复杂对象图、全量 Trace 分析和跨域根因分析，应优先使用异步任务。

必须支持：

- 进度查询。
- 任务取消。
- 失败恢复。
- 超时控制。
- 结果持久化。
- 任务清理。

---

## 16. 可观测性与审计

### 16.1 运行指标

Skill 系统自身也需要被监控。

建议指标：

- skill_invocation_total。
- capability_execution_total。
- capability_execution_duration。
- capability_execution_failure_total。
- capability_permission_denied_total。
- capability_approval_required_total。
- skill_workflow_duration。
- skill_context_size。
- skill_concurrency。
- skill_resource_usage。

### 16.2 审计字段

至少记录：

- audit_id。
- request_id。
- task_id。
- actor_id。
- agent_id。
- skill_id。
- skill_version。
- capability_id。
- target_id。
- authorization_id。
- operation_type。
- risk_level。
- started_at。
- completed_at。
- result_status。
- evidence_refs。

### 16.3 审计与业务数据分离

审计日志不应保存不必要的完整业务输入和原始分析文件。

审计记录必须能够引用对应任务和结果，但不应成为原始性能数据的副本。

---

## 17. 版本管理与兼容性

### 17.1 版本维度

必须区分：

- Product Version。
- Skill Version。
- Capability Version。
- Contract Version。
- Agent Adapter Version。
- Data Model Version。

### 17.2 兼容策略

- 新增可选输入字段：原则上向后兼容。
- 新增输出字段：原则上向后兼容。
- 删除字段：破坏性变更。
- 修改字段含义：破坏性变更。
- 修改权限要求：需要安全兼容性评估。
- 修改执行风险等级：必须重新评估授权。
- 修改结果状态语义：需要契约版本升级。

### 17.3 Skill 包发布

Skill 包必须包含：

- Skill ID。
- 版本号。
- 描述。
- 兼容性要求。
- 能力依赖。
- 权限要求。
- 风险级别。
- 文档。
- 示例。
- 校验信息。

建议支持：

- 本地 Skill。
- 内置 Skill。
- 企业内部 Skill。
- 经过审核的第三方 Skill。

第三方 Skill 不应默认获得本地文件、网络或 JVM 控制权限。

---

## 18. 测试与验收

### 18.1 单元测试

覆盖：

- Skill 元数据解析。
- Skill 定义校验。
- Capability 路由。
- 输入 Schema 校验。
- 输出 Schema 校验。
- 权限解析。
- 任务状态转换。
- 错误映射。
- 版本兼容性。

### 18.2 集成测试

覆盖：

- Agent 到 Skill 的调用。
- Skill 到 Capability 的路由。
- Capability 到 Application Service 的调用。
- Application Service 到分析引擎的调用。
- 审批和授权流程。
- 异步任务查询。
- 任务取消。
- 审计记录。
- 结果证据引用。

### 18.3 安全测试

覆盖：

- 越权调用。
- 伪造 Agent 身份。
- 伪造任务 ID。
- 重放请求。
- 提示注入。
- 恶意 Skill 元数据。
- 恶意文件名和路径。
- 敏感数据泄露。
- 未授权在线采集。
- 未审批动态增强。
- 并发资源耗尽。

### 18.4 分析正确性测试

必须验证 Agent 不会：

- 把 CPU Profile 样本数当作精确调用次数。
- 把 Wall-clock Profile 当作 CPU Profile。
- 把 RUNNABLE 当作正在消耗 CPU。
- 把 Heap Dump 当作历史分配记录。
- 把 GC Pause 与延迟相关性当作因果。
- 把线程 BLOCKED 数量当作死锁证据。
- 把 Trace 时间重叠当作父子调用关系。
- 将统计推断伪装成直接观测。
- 在证据不足时强行输出唯一根因。

### 18.5 验收标准

| 验收项 | 标准 |
|---|---|
| Skill 发现 | 能发现并加载有效 Skill |
| Skill 校验 | 能拒绝无效定义 |
| Capability 路由 | 能正确路由已注册能力 |
| 权限控制 | 能拒绝未授权操作 |
| 审批机制 | 高风险操作可要求审批 |
| 任务管理 | 支持异步、取消和查询 |
| 结果规范化 | 使用统一输出契约 |
| 证据引用 | 结果能够追溯 Evidence |
| 审计 | 完整记录关键调用 |
| 安全 | 不允许绕过核心安全控制 |
| 兼容性 | 支持 Skill 和 Capability 版本管理 |
| 多协议 | 不同接入协议保持语义一致 |

---

## 19. 分阶段实施规划

### 19.1 第一阶段：Skill 基础能力

实现：

- Skill Registry。
- Skill Loader。
- Skill Validator。
- Capability Contract。
- Capability Router。
- Skill Executor。
- 统一结果模型。
- 基础审计。

优先提供离线分析 Skill。

### 19.2 第二阶段：领域分析 Skill

实现：

- JVM Inspection。
- CPU Analysis。
- Memory Analysis。
- GC Analysis。
- Thread Diagnosis。
- Lock Diagnosis。
- Trace Analysis。
- Report Generation。

### 19.3 第三阶段：综合调查 Skill

实现：

- Performance Investigation。
- Root Cause Investigation。
- Regression Investigation。
- Evidence Correlation。
- Investigation Context。
- Hypothesis Management。

### 19.4 第四阶段：在线诊断 Skill

实现：

- Online Monitoring。
- CPU Profiling。
- Thread Diagnostics。
- Lock Diagnostics。
- Memory Diagnostics。
- Dynamic Method Tracing。

该阶段必须与 JPA-05 的运行时安全控制规范保持一致。

### 19.5 第五阶段：生态接入

实现：

- MCP Adapter。
- Agent Skill Exporter。
- HTTP Adapter。
- 多 Agent 框架适配。
- 企业级 Skill 管理。
- Skill 签名和发布验证。

---

## 20. 架构决策

| 决策编号 | 决策内容 |
|---|---|
| JPA-06-003-ADR-001 | Agent Skill 作为独立应用能力接入层 |
| JPA-06-003-ADR-002 | Skill 与 Capability 分离 |
| JPA-06-003-ADR-003 | 所有 Capability 通过 Application Service 执行 |
| JPA-06-003-ADR-004 | Rust 核心分析引擎保持确定性分析职责 |
| JPA-06-003-ADR-005 | Agent 负责任务理解、编排和结果解释 |
| JPA-06-003-ADR-006 | 统一 Capability Contract |
| JPA-06-003-ADR-007 | 支持同步、异步和工作流执行 |
| JPA-06-003-ADR-008 | 高风险运行时操作必须经过授权审批 |
| JPA-06-003-ADR-009 | 所有执行必须可审计 |
| JPA-06-003-ADR-010 | 支持 MCP，但不绑定 MCP |
| JPA-06-003-ADR-011 | Skill 使用版本化定义 |
| JPA-06-003-ADR-012 | 调查上下文与证据必须结构化持久化 |
| JPA-06-003-ADR-013 | Agent 不得绕过资源预算 |
| JPA-06-003-ADR-014 | 第三方 Skill 默认不获得任意系统执行权限 |

---

## 21. 与其他规范的关系

| 关联规范 | 关系 |
|---|---|
| JPA-01-001 业务能力架构规范 | 定义 Skill 可暴露的业务能力范围 |
| JPA-01-011 性能根因分析业务规范 | 定义根因调查业务语义 |
| JPA-01-013 Agent 智能诊断业务规范 | 定义 Agent 业务职责 |
| JPA-02-010 性能诊断与证据本体规范 | 定义 Finding 和 Evidence 语义 |
| JPA-02-012 统一性能数据模型规范 | 定义统一数据结构 |
| JPA-04-012 根因分析引擎规范 | 提供确定性根因分析能力 |
| JPA-05-006 诊断任务编排规范 | 提供运行时诊断任务编排 |
| JPA-05-007 生产环境安全控制规范 | 提供生产环境安全约束 |
| JPA-05-008 诊断操作审计规范 | 提供诊断操作审计 |
| JPA-06-001 桌面应用架构规范 | 定义桌面端能力集成 |
| JPA-06-002 CLI 架构规范 | 定义 CLI 能力集成 |
| JPA-06-004 可视化架构规范 | 定义分析结果展示 |
| JPA-06-005 报告系统架构规范 | 定义报告生成与导出 |
| JPA-07 技术架构系列 | 定义底层 Rust 技术实现 |

---

## 22. 最终约束

本产品的 Agent Skill 架构必须遵循以下约束：

1. Skill 是能力封装，不是分析引擎。
2. Capability 是标准化业务能力，不是任意内部函数。
3. Agent 不直接访问底层数据库和 JVM Attach 接口。
4. 所有执行必须通过应用服务。
5. 所有高风险操作必须遵守安全审批。
6. 所有分析结论必须区分观测、计算、关联和推断。
7. 所有关键结论必须能够追溯证据。
8. 所有执行必须受资源预算约束。
9. 所有 Skill 必须具有明确版本和兼容性要求。
10. 不同 Agent 接入协议必须共享同一套能力契约。
11. Agent 可以提出根因假设，但不能代替确定性分析引擎。
12. 证据不足时必须允许输出 UNKNOWN 或 INCONCLUSIVE。

**本规范的核心原则：通过统一 Capability Contract 将专业 JVM 分析能力开放给 Agent，同时保持分析引擎的确定性、安全边界和证据可追溯性。**