---
name: thread-diagnosis
description: Analyze thread states, pools and deadlock candidates (06-003 §7.5).
---

# Thread Diagnosis

## Purpose

把一份（或两份）thread dump 变成线程四段视图：状态分布、栈顶归因、死锁判定、等待图。

它给的是「这些线程此刻在做什么、谁在等谁」，**不**给「谁在烧 CPU」——那是采样 Profile 的事。

## Preconditions

- 能力：`diagnostic.thread`（真出口 `ThreadService::analyze`，读文本载体）。
- 权限：`dataset.read` + `metrics.read`（L1，离线）。
- 数据：一个已导入的 thread dump 数据集（文本载体）；缺载体按 `INCONCLUSIVE` 返回，不造空表。
- `jcmd Thread.print` 不含 ownable synchronizers 时，锁视图会缺一类事实并在披露里写明（不猜）。

## Workflow

1. `dataset_id` → 应用侧桥解析出 dump 文本路径。
2. 解析线程块 → 领域化 → 归一化 → 建等待图（含悬挂边与持锁冲突计数）。
3. 出四段视图：状态分布、栈顶归因、死锁判定、等待/持锁关系。
4. 两份 dump 的对照由调用方另行给第二载体；本 Skill 单次只判一份。

## Constraints

- **BLOCKED 数量不是死锁证据**：死锁必须由等待图上的环判定，计数只是表征（§18.4 第 6 条）。
- **RUNNABLE 不等于正在消耗 CPU**：RUNNABLE 只说明可运行，是否在跑取决于调度与采样（§18.4 第 3 条）。
- 长期 WAITING 不得直接判为死锁候选：无持锁关系就是无死锁依据。
- 缺 ownable synchronizers 是「未采到」，不得读成「没有 ownable 锁」。
- 线程身份冲突（同名不同 id）必须计入披露，不得静默合并。
- 本 Skill 不触目标进程。

## Output

- 输出键 `thread_analysis`（`manifest.outputs[0]`）：四段视图 + 等待图摘要 + 证据引用。
- 状态：出数为 `COMPLETED`；缺载体或身份冲突影响判定时为 `PARTIAL` / `INCONCLUSIVE`。
- 每条死锁判定带环上的线程与锁；无法判定时写明「无环即无死锁依据」。
- 结论字段带 Evidence 引用；限制披露原样透传。
