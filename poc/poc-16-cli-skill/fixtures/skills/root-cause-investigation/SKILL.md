---
name: root-cause-investigation
description: Cross-domain root cause candidates with evidence and verification plans (06-003 §7.6).
---

# Root Cause Investigation

## Purpose

跨域证据关联，输出根因候选（六态）与待授权验证计划。

## Preconditions

存在含异常检测结果与多域 Finding 的数据集。

## Workflow

1. 查询异常 2. 汇集多域证据 3. 因果候选图 4. 排序 5. 验证计划对象

## Constraints

不强制唯一根因；允许 UNKNOWN/UNDETERMINED；验证计划只产出不执行；不得把推断伪装成观测。

## Output

返回：root_cause_report（候选排序 + 证据 + 反证 + 验证计划对象）。所有结论字段带 Evidence 引用；无法支撑的部分显式标注限制，不伪造证据。
