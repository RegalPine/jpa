---
name: performance-report
description: Generate, export and inspect analysis reports (06-003 §3.2.7).
---

# Performance Report

## Purpose

把某个数据集的分析结果渲染成统一报告文档（Markdown / JSON），并可导出到工作区数据目录、给出可复核的 sha256 指纹。

它回答「把已经算出来的东西写成人能读的报告」，**不**产生新的分析结论：报告层不缓存、不另算、不补点。

## Preconditions

- 能力：`report.generate`（真出口 `report::*` 渲染器，按数据集类型选域）、`report.export`（渲染 + 落工作区导出目录 + sha256）。
- 权限：`dataset.read` + `report.create` + `report.export`（L0，纯离线渲染，不触目标进程，不需要审批）。
- 数据：一个已导入的数据集，且其类型落在既有渲染器覆盖的五类之内（GC / PROFILE / THREAD / HEAP / TRACE）。
- 类型不在这五类之内时不产出空报告：按 `INCONCLUSIVE` + 「本数据集类型没有对应的报告渲染器」披露返回，绝不拿别的域的报告顶替。

## Workflow

1. `dataset_id` → 应用侧桥 `ImportService::dataset_source_paths` 解析出可读路径（相对 raw 路径按工作区根还原）。
2. 按数据集类型选域渲染器；`format` 入参选 `markdown`（默认）或 `json`。
3. 渲染前**重跑一次**对应域的分析：报告层不缓存分析产物，本层也不另建一份缓存，因此报告里的数字与当场分析一致。
4. 免责与限制段前置：域分析给出的 caveat / disclaimer / limitation 逐条进文档，不因排版省略。
5. `report.export`：写到 `<数据目录>/skill-exports/report-<dataset_id>-<域>.<md|json>`，文件名只取数据集标识（不接受调用方给的字符串），并回 sha256 与字节数。

## Constraints

- **统计推断不得伪装成直接观测**：报告是转述，不得把推断结论改写成观测事实，也不得把 `INFERRED` / `UNKNOWN` 的质量档在文档里升格（§18.4 第 8 条）。
- 证据引用不可省略：每条结论字段必须能回到平台签发的 Evidence，报告层不代签证据。
- 渲染器只覆盖五类产物；缺渲染器即 `INCONCLUSIVE`，不造一份「综合报告」把没有的域写进去。
- 导出文件写在工作区数据目录下，**不受本调用回滚**：删除由文件系统侧负责，这一事实随产物披露。
- 本 Skill 只读离线载体：不触目标进程，因此不需要在线采集面，也不产生审批请求。

## Output

- 输出键 `report_document`（`manifest.outputs[0]`），内容为结构化文档 + 域标签 + 格式标签 + 证据快照；`report.export` 额外给出落盘路径、字节数与 sha256。
- 状态走八态：文档渲染成功为 `COMPLETED`；域分析本身只完成一部分为 `PARTIAL`；无对应渲染器为 `INCONCLUSIVE`。
- 每条结论字段带平台签发的 Evidence 引用；无法支撑的部分在 `limitations` 里显式列出，不伪造证据。
- 限制披露原样透传：上层不得因为「这是 Skill 的输出」而把限制段吞掉或改写。
