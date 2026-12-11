---
name: gc-analysis
description: "Analyze GC events: frequency, pause, throughput, heap trend (06-003 §7.4)."
---

# GC Analysis

## Purpose

统计 GC 频率、暂停、吞吐与堆变化。

## Preconditions

存在 GC 事件数据集（GC Log 或 JFR 事件）。

## Workflow

1. 事件规范化 2. 频率/暂停统计 3. 堆趋势 4. 异常趋势 5. 输出证据

## Constraints

GC Pause 与延迟同时上升不得直接认定因果；相关性 ≠ 因果。

## Output

返回：gc_analysis（指标表 + 证据引用）。所有结论字段带 Evidence 引用；无法支撑的部分显式标注限制，不伪造证据。
