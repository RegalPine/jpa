---
name: lock-diagnosis
description: "Analyze lock contention: waiters, holders, hotspots (06-003 §7.5)."
---

# Lock Diagnosis

## Purpose

从 thread dump 里抽出锁竞争事实：谁在等哪把锁、谁持有、热点锁排名。

它给的是「此刻的等待/持锁关系」，**不**给「这把锁是不是瓶颈」——那需要时间维度上的竞争频率，本 Skill 的输入里没有。

## Preconditions

- 能力：`diagnostic.lock`（真出口 `LockService::analyze`，判定输入是 thread dump）。
- 权限：`dataset.read` + `metrics.read`（L1，离线）。
- 数据：一个已导入的 thread dump 数据集；缺载体按 `INCONCLUSIVE` 返回（「锁竞争与锁图的判定输入是 thread dump；缺载体即无判定，不造空表」）。
- `top` 入参控制热点榜行数。

## Workflow

1. `dataset_id` → 应用侧桥解析出 dump 文本路径。
2. 解析锁事件与快照：等待者、持有者、等待时长（若载体含）。
3. 建锁图并统计：悬挂边（等的人找不到持有者）、持锁冲突（同一把锁多个持有者声明）。
4. 出热点榜与「等待却无声明持有者」的计数——这是载体缺口的直接读数。

## Constraints

- **BLOCKED 数量不是死锁证据**：死锁由等待图上的环判定，锁竞争热点不等于死锁（§18.4 第 6 条）。
- 热点榜只反映**这一份快照**的等待关系，不是竞争频率；不得读成「这把锁最慢」。
- 「等待却没有声明持有者」是载体缺口，不得读成「无人持有」。
- 持锁身份冲突必须计入披露，不得挑一个信。
- 本 Skill 不触目标进程。

## Output

- 输出键 `lock_analysis`（`manifest.outputs[0]`）：锁事件 + 快照数 + 热点榜 + 缺口计数 + 证据引用。
- 状态：出数为 `COMPLETED`；缺载体为 `INCONCLUSIVE`；身份冲突影响结论时为 `PARTIAL`。
- 缺口（悬挂边 / 无持有者声明 / ownable 缺失）逐条进 `limitations`，上层原样透传。
- 结论字段带 Evidence 引用。
