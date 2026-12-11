---
name: jvm-inspection
description: Inspect JVM environment, capability and compatibility (06-003 §3.2.1).
---

# JVM Inspection

## Purpose

检查 JVM 实例身份、能力与兼容性，输出 7 态能力画像。

## Preconditions

已知 JVM 实例 ID 或离线数据集；调用方持有 jvm.read / dataset.read。

## Workflow

1. 解析目标身份 2. 读取能力画像 3. 比对兼容矩阵 4. 输出证据引用

## Constraints

身份不只依赖 PID；权限不足返回明确状态，不伪装支持。

## Output

返回：environment_report（含能力 7 态与证据引用）。所有结论字段带 Evidence 引用；无法支撑的部分显式标注限制，不伪造证据。
