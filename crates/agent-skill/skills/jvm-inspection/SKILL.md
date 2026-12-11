---
name: jvm-inspection
description: Inspect JVM environment, capability and compatibility (06-003 §3.2.1).
---

# JVM Inspection

## Purpose

给出目标 JVM 的三样东西：环境指纹（host / deployment / application 三维）、本机 JVM 枚举与指定 PID 的身份档案、以及该 PID 的能力与兼容性画像。

它回答「这台机器上有没有、是什么样的 JVM、它支持哪些探测手段」，**不**回答「它为什么慢」。

## Preconditions

- 能力：`environment.inspect`（真出口 `DiagnosisService::environment_fingerprint`）、`jvm.inspect`（真出口 `MonitorService::jvm_list`，给了 `pid` 再走 `jvm_describe`）、`jvm.compatibility`（真出口 `MonitorService::jvm_capabilities`）。
- 权限：`jvm.read` + `dataset.read`（L1）。
- 在线采集面：`jvm.inspect` 与 `jvm.compatibility` 会触目标进程，因此必须由**平台配置**同时放开采集面并声明环境等级（§3.4 / O9）。默认档在 permission 段即被拒，Agent 侧无法自称采集权。
- `jvm.compatibility` 必须能定位到一个正整数 PID（显式 `pid`，或形如 PID 的 `jvm_instance_id`）；两者都没有就拒，不猜一个进程去探测（§18.3 第 4 条）。

## Workflow

1. `environment.inspect`：按 `host` / `deployment` / `application` 三维投影环境指纹；未提供实体标识的维度，该维字段投影为 `UNKNOWN` 并逐维披露。
2. `jvm.inspect`：枚举本机 JVM，分「已确认 / 未确认 / 来源分歧」三类如实并列；给了 `pid` 再取该 PID 的身份档案。
3. `jvm.compatibility`：对该 PID 生成能力档案，逐项标注「已探测 / 未探测 / 缺记录」。
4. 三条能力的产物并入同一输出键；任一条走不通都要留下它自己的状态与披露，不拿另一条的结果顶替。

## Constraints

- **统计推断不得伪装成直接观测**：能力画像与兼容性矩阵来自探测与记录比对，是推断；「未探测」「缺记录」必须保持原样，不得写成「不支持」（§18.4 第 8 条）。
- 身份不只依赖 PID：多路口径分歧（`divergences`）必须随产物给出，不得挑一个来源当唯一真相。
- `UNKNOWN` 维是结构性缺失，不等于「与基线无差异」。
- 「本轮未确认任何 JVM 实例」是**无候选**，不是「本机没有 JVM」。
- PID 未命中 ≠ 该进程不是 JVM；未命中只说明本轮枚举没有把它确认下来。
- 采集面与环境等级都由平台声明：只放开采集面而不声明等级，仍然拒（否则 §3.4 变成可绕的装饰）。

## Output

- 输出键 `environment_report`（`manifest.outputs[0]`），内容为三维环境指纹 + JVM 枚举/身份 + 能力兼容性画像 + 证据引用。
- 状态走八态：三条能力都出数为 `COMPLETED`；部分维度或部分探测项缺失为 `PARTIAL`；目标不可定位或无载体为 `INCONCLUSIVE`。
- 每条结论字段带平台签发的 Evidence 引用；无法支撑的部分在 `limitations` 里显式列出，不伪造证据。
- 限制披露原样透传：上层不得因为「这是 Skill 的输出」而把限制段吞掉或改写。
