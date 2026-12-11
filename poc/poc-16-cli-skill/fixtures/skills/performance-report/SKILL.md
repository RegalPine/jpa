---
name: performance-report
description: Generate, export and inspect analysis reports (06-003 §3.2.7).
---

# Performance Report

## Purpose

按统一报告文档模型生成与导出 JSON / Markdown / HTML。

## Preconditions

存在已分析的数据集或既有报告。

## Workflow

1. 汇集分析结果 2. 文档模型组装 3. 免责与限制段前置 4. 导出

## Constraints

报告不得把统计推断写成观测事实；证据引用不可省略。

## Output

返回：report_document（结构化文档 + 证据快照）。所有结论字段带 Evidence 引用；无法支撑的部分显式标注限制，不伪造证据。
