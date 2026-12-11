---
name: performance-regression
description: Compare two comparable windows and report regression verdicts (JPA-01-012).
---

# Performance Regression

## Purpose

在**两组可比数据**之间给回归判定：先做可比性校验，再出结论。

**A 为当前侧（被测侧）、B 为对照侧（基线侧）**——冻结 manifest 用的就是 `dataset_id_a` / `dataset_id_b` 这两个名字，平台按同一口径把 `dataset_id_a` 投影为主数据集锚点。

## Preconditions

- 能力：`test.inspect`（真出口 `DiagnosisService::list_baselines`）、`test.compare`（真出口 `DiagnosisService::baseline_board`）、`analysis.exception`（真出口 `DiagnosisService::detect`，八域）。
- 权限：`dataset.read` + `metrics.read`（L1，不触目标进程，不需要审批）。
- 数据：两个已导入的数据集 `dataset_id_a`（当前侧）与 `dataset_id_b`（对照侧）。
- 可比性必须声明：给 `comparability=direct|mapped`，或给 `incomparable_because=<原因>`；两者都不给即 `InvalidInput`。环境不可比时 `NOT_COMPARABLE` 是**硬门**，不得出回归判定。
- `target_id` 缺省时按数据集归属实体查询，并在产物里披露「本层不做无目标的全表扫」。

## Workflow

1. `test.inspect`：列出该目标的基线行；没有基线行是「未定界」，不是「性能没有退化」。
2. `test.compare`：出基线看板，逐行标 `can_bound`，并给出结论上限 `confidence_limit`；看板本身不完整时状态降为 `PARTIAL`。
3. `analysis.exception`：两侧**同口径各跑一次**检测（主侧走 `dataset_id_a` 锚点，对照侧走 `dataset_id_b`），未接线信号槽与未评估域如实计入。
4. 差分只在两侧同口径时成立；口径不一致就如实披露，不做归一化硬比。
5. 判定与可比性证据一并产出，判定不单独出现。

## Constraints

- **统计推断不得伪装成直接观测**：回归判定是统计推断，结论强度受 `confidence_limit` 封顶，不得在产物或报告里升格为观测事实（§18.4 第 8 条）。
- **在证据不足时不得输出唯一根因**：两侧不可比、基线未定界或看板不完整时，只能给「未定界 / 不可比」，不得挑一个指标当退化的唯一原因（§18.4 第 9 条）。
- 环境不可比不得判定回归：`NOT_COMPARABLE` 不是警告，是拒绝。
- **O6**：本 Skill 不升格为「根因判定」——只给回归判定与可比性证据，限制披露原样透传，上层不得因为「这是 Skill 的输出」把限制段吞掉或改写。
- 拿单侧结果说退化是禁止的：对照侧必须真跑，不拿 A 的产物顶 B 的数。
- 窗口（`window_start_ms` / `window_end_ms`）未声明时按全集处理并披露；跨窗口外推需要调用方显式给窗口。
- 本 Skill 只读离线载体：不触目标进程，因此不需要在线采集面，也不产生审批请求。

## Output

- 输出键 `regression_report`（`manifest.outputs[0]`），内容为判定 + 可比性证据 + 基线看板 + 双侧检测产物 + 证据引用。
- 状态走八态：双侧同口径出数为 `COMPLETED`；看板或检测只完成一部分为 `PARTIAL`；不可比/无基线为 `INCONCLUSIVE`。
- 每条结论字段带平台签发的 Evidence 引用；无法支撑的部分在 `limitations` 里显式列出，不伪造证据。
- 限制披露原样透传：上层不得因为「这是 Skill 的输出」而把限制段吞掉或改写。
