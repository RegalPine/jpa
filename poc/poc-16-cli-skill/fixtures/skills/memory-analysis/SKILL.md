---
name: memory-analysis
description: "Analyze heap snapshots: histogram, dominator tree, leak candidates (06-003 §7.3)."
---

# Memory Analysis

## Purpose

分析 Heap 快照：类直方图、支配树、泄漏候选与引用链。

## Preconditions

存在可读 Heap Dump；调用方持有 dump.read。

## Workflow

1. 快照校验 2. 直方图 3. 支配树 4. 引用路径 5. 泄漏候选 6. 输出证据

## Constraints

Heap Dump 是快照；Retained Size ≠ 可立即释放量；只输出 Leak Candidate。

## Output

返回：memory_analysis（直方图 + 支配树 + 候选链 + 证据引用）。所有结论字段带 Evidence 引用；无法支撑的部分显式标注限制，不伪造证据。
