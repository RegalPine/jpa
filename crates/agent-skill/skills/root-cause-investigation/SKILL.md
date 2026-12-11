---
name: root-cause-investigation
description: Cross-domain root cause candidates with evidence and verification plans (06-003 §7.6).
---

# Root Cause Investigation

## Purpose

跨域汇集证据，输出**根因候选**（假设 + 支持/矛盾证据 + 强度上限）与**待授权的验证计划对象**。

它是一条调查链，不是结论机：会话真落库，假设可被后续调用读回；验证计划只产出、不执行。

## Preconditions

- 能力：`analysis.exception`（真出口 `DiagnosisService::detect`，八域）、`analysis.root_cause`（真出口 `anomalies_for_target` + `explain_anomaly`）、`investigation.create`（真出口 `DiagnosisService::analyze`，真落库）、`investigation.extend`（真出口 `hypotheses_for_session`，经真实库读回）。
- 权限：`dataset.read` + `metrics.read`（L1，不触目标进程，不需要审批）。
- 数据：一个已导入的数据集；`analysis.root_cause` 需要该目标已有检测产出的异常行（先跑 `analysis.exception` 才有解释链对象）。
- `analysis.exception` 必须声明可比性：给 `comparability=direct|mapped`，或给 `incomparable_because=<原因>`；两者都不给即 `InvalidInput`。
- `investigation.create` 的必填项由调用方交代：`problem_statement`（问题陈述）、`scope`（§4.3 六档：`JVM_INSTANCE|APPLICATION|SERVICE|SERVICE_INSTANCE|ENDPOINT|TRACE_GROUP`）；`target_type` 必须与 `scope` 同族，否则 `DiagnosticContext` 校验不过。`symptom` 取 §5.4 十类标签（如 `GC_PRESSURE`）。

## Workflow

1. `analysis.exception`：按八域跑检测；未接线的信号槽计入 `unwired_slots`、未评估的域计入 `not_evaluated`，都如实披露。给了 `dataset_id_b` 时**两侧同口径各跑一次**——拿单侧结果说退化是 §18.4 禁的那类事。
2. `analysis.root_cause`：按目标取异常行，再对异常取解释链；目标有多条异常时只解释首条（按落库顺序）并披露其余条数。
3. `investigation.create`：建调查会话并落库；会话身份取**本次 Skill 调用的幂等键**，于是同一次调用内 create 与 extend 在数据库层面串得起来，跨调用不共用。
4. `investigation.extend`：按 `session_id`（缺省即本次调用的幂等键）读回假设清单。
5. 汇集多域证据成因果候选图并排序；验证计划作为**对象**产出，交由审批与人工执行，本 Skill 不自执行（O9）。

## Constraints

- **在证据不足时不得输出唯一根因**：结论是「假设 + 支持/矛盾证据 + 强度上限」三件套，不是单点因果断言；允许 `UNKNOWN` / `UNDETERMINED`（§18.4 第 9 条）。
- **统计推断不得伪装成直接观测**：检测与解释链都是统计推断，产物里的 `reads_as_clean=false`、`partial=true`、`confidence_limit` 等标记必须原样带出（§18.4 第 8 条）。
- **O6**：本 Skill 不升格为「根因判定」——限制披露原样透传，上层不得因为「这是 Skill 的输出」把限制段吞掉或改写。
- 「查不到异常」不是「没有异常」；读回为空有两种事实（会话不存在 / 存在但没生成假设），本层不猜是哪一种。
- 目标已有的异常只记为 `CORRELATED_WITH`，不算支持证据。
- 本 Skill 只读离线载体：不触目标进程，因此不需要在线采集面，也不产生审批请求。

## Output

- 输出键 `root_cause_report`（`manifest.outputs[0]`），内容为候选排序 + 证据 + 反证 + 验证计划对象 + 会话标识。
- 状态走八态：检测与解释链都出数为 `COMPLETED`；部分域未评估或部分能力缺输入为 `PARTIAL`；无异常可解释/无假设可读回为 `INCONCLUSIVE`。
- 每条结论字段带平台签发的 Evidence 引用；无法支撑的部分在 `limitations` 里显式列出，不伪造证据。
- 限制披露原样透传：`limitations` / `gaps` / `disclaimers` 三段逐条进产物，一条都不合并、不改写。
