# WP-P5-009 泄漏候选分析 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §10 `JPA-WP-P5-009`（识别可疑引用链、长期保留结构和异常对象集合）为准。规范来源 `JPA-04-005` §2.7、§4.6 关键语义约束（**只输出候选，永不输出「泄漏」结论**）+ POC-04 §7.6。

## 1. 代码版本

Git `3327fc0`（main）+ Stage 7 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/analysis-memory/src/leak.rs`：**启发式全部在本模块**（domain 禁启发式）；每条 `LeakCandidate` 带候选理由 / 证据链 / 置信度 / **反证条件**（什么数据形态下这条候选不成立）；`Finding` 走 `domain::finding` 既有载体。四个探测器 h1~h4（单点支配 / 类集中 / loader-idom 链 / 计数+retained 双阈值）。

## 2. 构建结果

唯一 P5 门禁轮 `docs/reports/evidence/20261203T013941Z/`。本包直接目标：**`jpa_analysis_memory` lib 33 passed**（leak 6 例在内）+ CLI 黑盒 `leak_candidates_carry_reason_and_disproof_and_never_say_leak`。全库同轮 **1991 passed / 104 目标 / 5 ignored / 0 failed**。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 空语义 | `empty_scan_returns_no_candidates` | 空图 0 候选（不虚构嫌疑对象） |
| h1~h4 触发面 | `h1_hits_when_single_node_dominates`、`h2_hits_when_class_concentrates`、`h3_requires_loader_on_idom_chain`、`h4_requires_both_count_and_retained_thresholds` | 四个探测器各自的触发条件逐个验证：h3 必须出现在 idom 链上、h4 必须同时过计数与 retained 双阈值（单条件不触发） |
| **禁词** | `forbidden_word_never_appears_in_any_reason` | **任何理由文本都不含「泄漏」结论词**（§4.6 关键语义约束的机械可检形式） |
| CLI 出口 | `crates/app-cli/tests/memory_gc.rs::leak_candidates_carry_reason_and_disproof_and_never_say_leak` | 黑盒再验：候选带 reason 与 disproof 字段、禁词在真实 CLI 输出上复检 |
| 快照不证历史 | leak 6 例中「快照不足以断言历史」负例（plan Stage 5.3 要求） | 单快照不产生「历史趋势」类候选——长期保留结构的判断只表述为「当前快照下」 |

## 4. 测试数据版本

构造图（common/mod.rs，h1~h4 各自的触发/不触发形态成对构造）+ `tests/fixtures/hprof/synthetic/synthetic-h0-id8.hprof`（CLI 黑盒）。**Mock/合成数据的角色（§16.3）**：构造图从 domain 对象组装，触发面是手算可验的。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`（门禁轮 04 步）。

## 6. 性能数据

候选扫描是单遍支配树遍历，规模档无独立实测（同 **D-90**）。无「误报率/召回率」数字：没有真实泄漏案例的 ground truth（GD-P10 是健康负载），**不伪造命中率**（§16.3 第 7 条）。

## 7. 已知限制

1. **四探测器阈值是常量非配置**：h1~h4 的触发阈值无 CLI 旋钮（同 WP-P5-008 第 3 条），且**无真实泄漏案例验证过触发面**（GD-P10/GD-P11 为健康负载，⇒ D-89 族）。
2. **置信度是标签不是分数**：候选带相对置信标签，不做跨候选排序打分（避免伪精度）。
3. 反证条件是**数据形态描述**（文本），不是可自动执行的反证谓词——「这条候选在什么数据下不成立」由读报告的人判断。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。判定关键在 §16.3 第 5/6/7 条：四个触发面成对验证（触发 + 不触发）、空图零候选、禁词机械可检（内联 + CLI 黑盒双重）、「快照不证历史」负例在位。**候选制（永不输出结论）是本包的验收锚点**：`forbidden_word_never_appears_in_any_reason` 把 §4.6 语义约束做成了可执行断言。零新增外部依赖。
