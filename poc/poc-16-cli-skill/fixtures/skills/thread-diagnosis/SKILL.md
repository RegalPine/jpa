---
name: thread-diagnosis
description: Analyze thread states, pools and deadlock candidates (06-003 §7.5).
---

# Thread Diagnosis

## Purpose

分析线程状态分布、线程池饱和与死锁候选。

## Preconditions

存在 Thread Dump 或线程事件数据集。

## Workflow

1. 状态统计 2. 长等待识别 3. 线程池分析 4. 死锁候选（等待环证据）

## Constraints

单次 Dump 只能输出死锁候选；RUNNABLE ≠ 正在消耗 CPU；虚拟线程身份独立。

## Output

返回：thread_analysis（状态分布 + 候选证据）。所有结论字段带 Evidence 引用；无法支撑的部分显式标注限制，不伪造证据。
