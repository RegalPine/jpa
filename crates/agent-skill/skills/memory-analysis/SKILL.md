---
name: memory-analysis
description: "Analyze heap snapshots: histogram, dominator tree, leak candidates (06-003 §7.3)."
---

# Memory Analysis

## Purpose

把一份堆转储变成类直方图、保留大小排名与**泄漏候选**清单。

它给的是「此刻谁占着内存、谁被谁持有着」，**不**给「历史上分配过什么」，也不指认「这就是泄漏」——只出候选。

## Preconditions

- 能力：`analysis.memory`（真出口 `MemoryService::analyze`，dataset→HPROF 路径走应用侧桥）。
- 权限：`dataset.read` + `dump.read`（L1，离线读已落盘载体）。
- 数据：一个已导入的 HPROF 数据集；来源清单里没有可识别的 HPROF 时按 `INCONCLUSIVE` 返回，不拿别的域文件凑数。
- 触目标进程取 dump 属于 L3/L4 高风险操作，**不在本 Skill 内**：本 Skill 只读已落盘载体，取 dump 走审批链。

## Workflow

1. `dataset_id` → 应用侧桥解析出 HPROF 载体路径（数据集来源清单里第一份 HPROF）。
2. 解析 → 建对象图（可达性策略默认 `StrongOnly`，不把弱引用算成保留）。
3. 出类直方图与保留大小排名；`top` 入参控制行数。
4. 泄漏候选按「被长期持有且体积可观」筛选，输出为候选而非结论。

## Constraints

- **堆转储不是历史分配记录**：它只是某一时刻的快照，分配速率与历史峰值都不可从它推出（§18.4 第 4 条）。
- 泄漏候选不得写成「确认泄漏」：确认需要时间序列或多次快照，单份快照只能给候选。
- 可达性策略必须写进披露：弱引用是否计入保留会直接改变排名。
- 保留大小是「从根可达的字节数」，不等于「该类实例自身字节数」。
- 本 Skill 不触目标进程，不产生审批请求。

## Output

- 输出键 `memory_analysis`（`manifest.outputs[0]`）：类直方图 + 保留排名 + 泄漏候选 + 证据引用。
- 状态：出数为 `COMPLETED`；载体不可用为 `INCONCLUSIVE`。
- 每条候选带「为什么它是候选」的判据与反例条件；无法支撑的部分在 `limitations` 里显式列出。
- 结论字段带 Evidence 引用；限制披露原样透传。
