# WP-P3-011 死锁候选检测 —— 验收证据（P6 补账）

依据 `JPA-09-002` §16.2；包名取该规范 §8 `JPA-WP-P3-011`（建立等待图并检测循环等待关系）。**P3 遗留项，按 plan 裁定 O2 并入 P6 Stage 4 交付**（plan §Stage 4 验收对账原文：「与 POC-11 的 **11 份 dump + 6 种 Deadlock mode** 对账，死锁候选与 JVM 自述 `Found one Java-level deadlock` 保持 **11/11 一致**」）。

## 1. 代码版本

Stage 4 commit `7936afb`（main）；域实体在 Stage 2 commit `69b89b6`。实现位于 `crates/analysis-thread/src/deadlock.rs`：`DeadlockInput` / `DeadlockReport` / `detect()`，报告自带两个判定器 **`agrees_with_jvm_self_report()`** 与 **`negative_is_assertable()`**；实体侧 `DeadlockCandidate` / `DeadlockGrade` / `DeadlockType` / `SelfReportConsistency` / `WaitHopEvidence`。

## 2. 构建结果

唯一 P6 门禁轮 `docs/reports/evidence/20261203T161148Z/`。本包直接目标：**`jpa_analysis_thread` `tests/deadlock.rs` 14 passed** + lib 37 passed 内死锁段 + `tests/guardrails.rs` 内两例死锁护栏 + CLI `jpa thread deadlock` 黑盒 `gd_s07_thread_deadlock_reconciles_the_golden`。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 覆盖面自证 | `poc11_dump_table_covers_eleven_files` / `poc11_covers_every_deadlock_mode` | 11 份 dump、6 种 Deadlock mode **全部实际参与**（防空跑：清单本身被断言） |
| 11/11 对账 | `poc11_matches_golden_numbers_and_jvm_self_report` | 候选环与 JVM 自述 `Found one Java-level deadlock` **11/11 一致**，`jvm_self_report_sections = 2` |
| 假阳性负例 | `poc11_false_positive_dumps_yield_no_cycle` | 不含死锁的 dump 必须出 0 环（正向 11/11 的另一半） |
| 定位方式 | `poc11_cycle_hops_are_located_by_content_not_line_number` | 逐跳按**内容**定位而非行号（行号会随 `-l` 变体漂移） |
| 单快照禁令 | `single_snapshot_never_confirms_a_deadlock` / `guardrails::one_snapshot_never_confirms_a_deadlock_even_when_jvm_says_so` | 单次 dump 只能给 CANDIDATE，**即使 JVM 自述写了 deadlock 也不升格为确认** |
| 缺段封顶 | `guardrails::the_missing_ownable_section_caps_the_grade_but_never_erases_the_cycle` | 缺 `-l` 段封顶等级但**不抹掉已看到的环**（两种失真都不允许） |
| 图降级 | `dangling_wait_edges_are_counted_and_downgrade_the_graph` | 悬挂边计入并降级整图置信度 |
| 重入负例 | `reentrant_self_wait_never_becomes_an_edge` | 自等（重入）不构成边——否则每个重入线程都是自环死锁 |
| 预算声明 | `cycle_budget_is_declared_not_silently_truncated` | 环枚举预算耗尽时声明，不静默截断 |
| 类型不混 | `monitor_only_contention_is_not_reported_as_deadlock` | 只有 monitor 竞争而无环时不报死锁 |
| golden 逐数 | `gd_s07_primary_fixture_matches_golden_counts` / `gd_s07_cycle_hops_and_kind_match_golden` | `GD-S07` 实测 **2 环 / 4 线程 / 每环 node 4 / hop 4**，两环类型 `MonitorDeadlock` + `OwnableSynchronizerDeadlock`，自述一致性 Consistent |
| 变体对齐 | `gd_s07_jstack_l_variant_shifts_lines_by_one_but_keeps_the_cycles` | `jstack -l` 变体行号整体 −1 但环不变（golden 的 `variants` 段） |
| ABSENT 不吞 | `ownable_section_absence_is_not_read_as_zero_holders` | 缺段读 ABSENT，不读成「无人持有」 |

## 4. 测试数据版本

`poc/poc-11-analysis/` 的 11 份 dump（POC-11 §验收表）+ `tests/fixtures/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/{thread-dump.txt,thread-dump-2.txt,thread-dump-l.txt,stdout.txt}`；`tests/golden/thread/GD-S07-deadlock-wait-graph.yaml`（cycles 逐跳带 `wait_line` / `owner_hold_line`，`constraints.single_dump_semantics` / `reentrancy` / `absence_not_zero` 三条约束）。

## 5. 测试环境

Darwin 26.7.3 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`；JVM 自述取自夹具内 `stdout.txt`（`Found one Java-level deadlock` 原文），非人工转写。

## 6. 性能数据

环枚举的遍历预算是 `GraphInput.max_depth`，由 `traversal_budget_is_valid()` 判「`max_depth > 0`」——非法预算下拒绝遍历、候选与否定结论一并作废（`cycle_budget_is_declared_not_silently_truncated`）。`GD-S07`（31 线程 / 8 边 / 2 环）与 POC-11 11 份 dump 全量跑在毫秒级但**未做规模曲线**（同 D-90 族）。实测 `single_snapshot_ceiling = CANDIDATE`、`negative_is_assertable = false`（单快照无法断言「没有死锁」）。

## 7. 已知限制

1. **`negative_is_assertable = false`**：在单快照条件下无法断言不存在死锁——本包输出永不为「无死锁」结论，只输出「未发现环 + 不可断言」。
2. 只覆盖 monitor 与 `OwnableSynchronizer` 两源；`LockSupport.parkNanos` 类无主等待不构成图边，属已知盲区（`JPA-04-007` 定稿稿已声明）。
3. 跨快照的死锁持续性（是否一直卡着）无法判定——需要第三份以上快照且时间可比。

## 8. 验收结论

**ACCEPTED（P6 补账，带 §7 限制）**。plan §Stage 4 的验收对账（11/11 + 不误归属 + 单快照不断言）逐条有独立用例，且正反两向（有环必检 / 无环必不报）都钉住；满足 §16.3 第 4/5/6/7 条。零新增外部依赖。
