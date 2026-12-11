---
name: trace-analysis
description: Analyze trace trees, span links and critical path (06-003 §7.6).
---

# Trace Analysis

## Purpose

把一份 OTLP 调用链数据集变成三样东西：Trace 树与 Span Link 完整性、关键路径（Critical Path）、以及每条结论对应的证据引用。

它回答「这条链上时间花在哪、哪里断了」，**不**回答「哪个 Span 是这次变慢的原因」——那需要 `jpa.root-cause-investigation` 在有对照的前提下给出。

## Preconditions

- 能力：`analysis.trace`（真出口 `TraceService::analyze`，按数据集登记的原始载体现读现算）。
- 权限：`dataset.read`（L1，只读离线载体，不触目标进程，不需要审批）。
- 数据：一个已导入的数据集，且其来源清单里存在可识别的 OTLP 载体（`.pb` / `.json` / `.jsonl`）。
- 缺载体时不产出空树：按 `INCONCLUSIVE` + 「登记的来源里没有 OTLP 载体」披露返回，绝不拿别的域的文件凑数。

## Workflow

1. `dataset_id` → 应用侧桥 `ImportService::dataset_source_paths` 解析出可读路径（相对 raw 路径按工作区根还原）。
2. 按载体特征挑出 OTLP 文件；挑不出即 `INCONCLUSIVE`。
3. 构建 Trace 树：父子关系只认 Span 自己的 `parent_span_id`，不认时间包含关系。
4. 完整性检测：缺父 Span、重复 Span ID、悬空 Span Link 逐条计入，不静默丢弃。
5. 关键路径按 Span 自身耗时累加；`focus` 入参可把路径收窄到某个操作名，不给就按整棵树算。
6. 与 JVM 侧的关联（线程名 / 线程 dump）只在有载体时给出，并带置信度，不做无条件关联。

## Constraints

- **Span 时间重叠不等于父子调用**：两个 Span 时间区间重叠只说明并发或包含的可能，父子关系只能由 `parent_span_id` 判定（§18.4 第 7 条）。
- 缺失的 Span 不伪造：断链处如实留缺口，不得为了「树好看」补一个零耗时节点。
- 关键路径是**本数据集本窗口**的事实；跨 Trace 外推需要调用方显式给窗口。
- Span 耗时是墙钟区间，包含等待；不得读成「这段 CPU 忙了这么久」（那是 `jpa.cpu-analysis` 的口径）。
- 本 Skill 只读离线载体：不触目标进程，因此不需要在线采集面，也不产生审批请求。

## Output

- 输出键 `trace_analysis`（`manifest.outputs[0]`），内容为关键路径 + 完整性检测 + 证据引用。
- 状态走八态：整棵树可算为 `COMPLETED`；有断链但仍可出路径为 `PARTIAL`；缺载体为 `INCONCLUSIVE`。
- 每条结论字段带平台签发的 Evidence 引用；无法支撑的部分在 `limitations` 里显式列出，不伪造证据。
- 限制披露原样透传：上层不得因为「这是 Skill 的输出」而把限制段吞掉或改写。
