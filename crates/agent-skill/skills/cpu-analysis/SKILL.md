---
name: cpu-analysis
description: Analyze CPU profiling data and identify hot methods (06-003 §7.2).
---

# CPU Analysis

## Purpose

从一份 CPU 采样 Profile 里找出热点方法与热点栈，并给出**口径**（采样类型、权重单位、可加性）供调用方判断这些数字能读到什么程度。

它给的是「哪里在花时间」，**不**给「调用了多少次」，也不给「改了它能快多少」。

## Preconditions

- 能力：`profile.inspect`（`ImportService::inspect_dataset` + `CpuService::quality`）、`profile.cpu`（`CpuService::analyze`）、`profile.compare`（`CpuService::analyze` + `DiffMode::Window`）。
- 权限：`dataset.read` + `profile.analyze`（L1，离线）。
- 数据：一个已导入的采样 Profile 数据集（collapsed / JFR 执行采样）。
- 权重单位或采样类型未声明时，聚合数字**不给**：`profile.compare` 会以 `PARTIAL` 返回「没有任何样本能建立可加性口径」。

## Workflow

1. `profile.inspect`：先出数据集质量档案（类型 / 状态 / 行数 / 字节 / 质量），把「这份数据能不能聚合」这件事先说清。
2. `profile.cpu`：热点归因——样本数、栈数、合计权重、四轴表（自身 / 合计 / 调用者 / 被调用者）。
3. `profile.compare`：窗口差分；两侧都无可比样本时按「未检出」而不是「无回归」读。
4. `top` 入参控制榜单行数；`profile_type` 声明采样类型（不给则按数据集推断并在披露里写明）。

## Constraints

- **样本数不等于调用次数**：采样是抽样，样本数只反映时间占比（§18.4 第 1 条）。
- **Wall-clock 采样不得当 CPU 采样读**：两者的时间口径不同，混读会把「等 IO」算成「烧 CPU」（§18.4 第 2 条）。
- 自身权重与合计权重必须保留权重单位；跨栈聚合需要明确聚合方式，否则不给聚合数字。
- 差分只在两侧同口径时成立；口径不一致时如实披露，不做归一化硬比。
- 本 Skill 只读离线载体，不触目标进程。

## Output

- 输出键 `cpu_analysis`（`manifest.outputs[0]`）：质量档案 + 热点榜 + 四轴表 + 差分结论 + 证据引用。
- 状态：出数为 `COMPLETED`；口径不足为 `PARTIAL`；无可比样本为 `INCONCLUSIVE`。
- `caveats` 逐条列出权重口径的注意事项（如 `SAMPLE_COUNT` / `SELF_WEIGHT` / `TOTAL_WEIGHT` 的读法），上层必须原样透传。
- 结论字段带 Evidence 引用；无法支撑的部分显式标注限制。
