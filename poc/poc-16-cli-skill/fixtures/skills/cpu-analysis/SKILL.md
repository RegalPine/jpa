---
name: cpu-analysis
description: Analyze CPU profiling data and identify hot methods (06-003 §7.2).
---

# CPU Analysis

## Purpose

分析 CPU Profile 样本与热点方法/线程/栈。

## Preconditions

存在合法 Profile 数据集；调用方持有 dataset.read。

## Workflow

1. 检查 Profile 元数据 2. 校验类型 3. 质量检测 4. 热点聚合 5. 输出证据

## Constraints

Sample Count ≠ 调用次数；CPU 与 Wall-clock 不混用；热点不是根因。

## Output

返回：cpu_profile_analysis（热点清单 + 采样质量 + 证据引用）。所有结论字段带 Evidence 引用；无法支撑的部分显式标注限制，不伪造证据。
