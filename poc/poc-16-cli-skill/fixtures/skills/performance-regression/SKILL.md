---
name: performance-regression
description: Compare two comparable windows and report regression verdicts (JPA-01-012).
---

# Performance Regression

## Purpose

两组可比数据的回归判定：先可比性校验，再出结论。

## Preconditions

两组数据集指纹可比（NOT_COMPARABLE 时拒绝判定）。

## Workflow

1. 环境指纹比对 2. 可比性校验 3. 差分 4. 判定 5. 输出证据

## Constraints

环境不可比不得判定回归（NOT_COMPARABLE 是硬门）。

## Output

返回：regression_report（判定 + 可比性证据）。所有结论字段带 Evidence 引用；无法支撑的部分显式标注限制，不伪造证据。
