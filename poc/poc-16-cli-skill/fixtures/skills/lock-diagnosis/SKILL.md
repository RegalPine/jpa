---
name: lock-diagnosis
description: "Analyze lock contention: waiters, holders, hotspots (06-003 §7.5)."
---

# Lock Diagnosis

## Purpose

分析锁等待/持有关系与竞争热点。

## Preconditions

存在锁事件数据集（Monitor / AQS / Synchronizer）。

## Workflow

1. 锁事件规范化 2. 竞争统计 3. 锁依赖图 4. 热点排序 5. 输出证据

## Constraints

时间重叠 ≠ 调用/因果；每条关联保留方法 + 置信度。

## Output

返回：lock_analysis（热点 + 依赖图证据）。所有结论字段带 Evidence 引用；无法支撑的部分显式标注限制，不伪造证据。
