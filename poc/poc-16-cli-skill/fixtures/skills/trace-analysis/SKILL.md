---
name: trace-analysis
description: Analyze trace trees, span links and critical path (06-003 §7.6).
---

# Trace Analysis

## Purpose

分析 Trace 树、Span Link 完整性与关键路径。

## Preconditions

存在 OTLP 数据集。

## Workflow

1. Trace 树构建 2. 完整性检测 3. Critical Path 4. 与 JVM 关联 5. 输出证据

## Constraints

缺失 Span 不伪造；时间重叠 ≠ 调用关系；关联必须带置信度。

## Output

返回：trace_analysis（关键路径 + 完整性 + 证据引用）。所有结论字段带 Evidence 引用；无法支撑的部分显式标注限制，不伪造证据。
