---
name: gc-analysis
description: "Analyze GC events: frequency, pause, throughput, heap trend (06-003 §7.4)."
---

# GC Analysis

## Purpose

把一份 GC 日志（或 JFR 里的 GC 事件）变成可读的四组数字：停顿频次、停顿分布、吞吐占比、堆水位趋势。

它回答「这段时间 GC 做了什么」，**不**回答「GC 是不是这次变慢的原因」——后者只能由 `jpa.root-cause-investigation` 在有对照与证据的前提下给出。

## Preconditions

- 能力：`analysis.gc`（真出口 `GcService::analyze_gc_log_file`，按数据集登记的原始载体现读现算，D-88 的 CLI 通道）。
- 权限：`dataset.read` + `metrics.read`（L1，不触目标进程，不需要审批）。
- 数据：一个已导入的数据集，且其来源清单里存在可识别的 GC 日志（`.log` / `.gclog` / 文件名含 `gc`）。
- 缺载体时不产出空表：按 `INCONCLUSIVE` + 「登记的来源里没有 GC Log 文件」披露返回，绝不拿别的域的文件凑数。

## Workflow

1. `dataset_id` → 应用侧桥 `ImportService::dataset_source_paths` 解析出可读路径（相对 raw 路径按工作区根还原）。
2. 按文件名特征挑出 GC 日志；挑不出即 `INCONCLUSIVE`。
3. 走 `jpa_data_format` 门面解析，再走 `jpa_data_access::normalize_gc_log` 归一化——与落库同一条路径，本层不写第二份归一化表。
4. 按收集器臂分别统计：Young / Full / Remark / Cleanup 计数与暂停分布、吞吐占比、堆 Before-After 趋势。
5. `collector` 入参可收窄到单一收集器臂；不给就全臂如实并列，不合并成一条平均值。

## Constraints

- **GC 暂停与延迟的相关性不是因果**：两者同时上升只说明共变，不构成因果结论（§18.4 第 5 条）。
- 吞吐占比与堆趋势都是**本数据集本窗口**的事实；跨窗口外推需要调用方显式给出窗口参数。
- 收集器臂不合并：把 G1 与 Parallel 的暂停均值混成一个数会让「哪个臂在变慢」不可回答。
- 归一化口径只有一份（落库那条），本 Skill 不做二次平滑、不做插值补点。
- 本 Skill 只读离线载体：不触目标进程，因此不需要在线采集面，也不产生审批请求。

## Output

- 输出键 `gc_analysis`（`manifest.outputs[0]`），内容为各收集器臂的指标表 + 证据引用。
- 状态走八态：全臂出数为 `COMPLETED`；只有部分臂可算为 `PARTIAL`；缺载体为 `INCONCLUSIVE`。
- 每条结论字段带平台签发的 Evidence 引用；无法支撑的部分在 `limitations` 里显式列出，不伪造证据。
- 限制披露原样透传：上层不得因为「这是 Skill 的输出」而把限制段吞掉或改写。
