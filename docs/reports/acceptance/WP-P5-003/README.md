# WP-P5-003 HPROF 流式解析 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §10 `JPA-WP-P5-003`（大文件分块、索引、资源控制和失败恢复）为准。规范来源 `JPA-03-007` §3.7（流式）、POC-04 §7.4 第 10 项（失败恢复）。

## 1. 代码版本

Git `3327fc0`（main）+ Stage 7 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/parser-hprof/src/stream.rs`：分块读取 + 两级索引（objId → 位置/类/深度，可 `reuse_index` / `take_index` 复用）+ 资源预算 + 失败恢复（checkpoint 六字段）；经 `BatchWriter` 流式交付，`OutcomeCounts` 三档计数 + `ParseReport.confidence_limit` 表达降级，`ParseIssue` 逐条记账（`note_bad` / `take_issues`）。

## 2. 构建结果

唯一 P5 门禁轮 `docs/reports/evidence/20261203T013941Z/`。本包直接目标：**`jpa_parser_hprof` lib 22 passed**（同目标族）+ `tests/real_dump.rs` 6 passed。全库同轮 **1991 passed / 104 目标 / 5 ignored / 0 failed**。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 资源预算 | `seven_budget_levers_are_all_wired`、`declared_length_larger_than_file_does_not_allocate_a_huge_buffer` | 七个预算杠杆全接线（计划 §Stage 3.1）；声明长度超文件时按文件实际大小截断，**不做巨量预分配** |
| 失败恢复 | `truncated_segment_and_abrupt_eof_never_panic`、`gd_p10_truncated_input_does_not_panic` | 截断段与突然 EOF 都不 panic（POC-04 §7.4 第 10 项）；真实 dump 截断臂同验 |
| 检查点 | `checkpoint_emits_every_n_segments_with_all_six_fields` | 检查点每 N 段产出且六字段齐备（恢复点可续） |
| 空输入诚实性 | `a_header_only_input_yields_an_empty_but_honest_report` | 只有头的输入产出**空但诚实**的 report（0 对象 + 降级说明），不假装解析了东西 |
| 确定性 | `gd_p10_two_pass_parse_is_deterministic` | 两遍扫描在真实 dump 上重复执行结果逐字节一致 |

## 4. 测试数据版本

与 WP-P5-001/002 同一夹具集：`tests/fixtures/hprof/synthetic/`（`malformed-truncated.hprof` 8 331 B 直接打截断路径）+ GD-P10 真实双臂（截断臂由测试内运行时截断构造）。**Mock/合成数据的角色（§16.3）**：同 WP-P5-002——输入全部是磁盘字节，无对象反向喂入。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`（门禁轮 04 步）。

## 6. 性能数据

同轮日志：lib 用例合计 **0.00 s**。索引与分块的规模化行为由 POC-04-scale 三档承担（POC-07 §8.3 的 A/B 臂实测：A 臂建索引比列式提交点贵 41 倍，故元数据落 SQLite、高频观测落自研分块列式——裁定见 `docs/adr/JPA-ADR-007`，⇒ WP-P5-004）。`crates/analysis-memory/tests/` 的键基数实测基准属 WP-P5-005（本轮未建独立 resource_budget.rs，⇒ 清单 **D-90**）。

## 7. 已知限制

1. **两级索引只在单文件会话内有效**：跨 dump 共享索引不在本包范围（对象身份快照上下文纪律禁止跨快照判同）。
2. checkpoint 恢复是「从检查点重扫」而非「从检查点续读」：失败恢复路径在构造件上验证过形状，真实大文件的中途断点续扫未实测（⇒ D-90 同族）。
3. 并行分片解析未实现（单线程确定序，沿 P4 analysis-cpu 范式；并行不改结果的 1/2/4/8 worker 断言面属 plan Test Plan 未落地项 ⇒ **D-90**）。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。判定关键在 §16.3 第 5/6/7 条：截断、EOF、超长声明、空输入四类异常路径各有「不 panic / 截断到实际大小 / 空而诚实」的显式断言；预算杠杆与检查点字段有钉面用例；真实 dump 截断臂证明负例不是构造件专属。零新增外部依赖。
