# WP-P6-011 Critical Path 分析 —— 验收证据

依据 `JPA-09-002` §16.2；包名取该规范 §11 `JPA-WP-P6-011`（实现考虑并行执行、时间重叠和异步链接的关键路径分析）。规范来源 `JPA-01-008` 调用链分析业务规范、`JPA-02-011` 时间与关联语义、`JPA-04-009`。

## 1. 代码版本

Stage 5 commit `fba7cc1`（main）。实现位于 `crates/analysis-trace/src/critical_path.rs`（9 例）。plan §Stage 5 硬约束：**时间重叠 ≠ 调用关系**必须做成机械可检断言（内联禁词 + 用例黑盒双侧），并行分支不得累加进串行路径，异步交接处必须是时间缺口。

## 2. 构建结果

唯一 P6 门禁轮 `docs/reports/evidence/20261203T161148Z/`。本包直接目标：**`jpa_analysis_trace` lib 48 passed**（critical_path 9 例在内）+ `tests/golden_trace.rs::c2_overlap_is_counted_but_never_becomes_an_edge` + CLI 黑盒 `gd_p25_critical_path_never_turns_overlap_into_an_edge`（`jpa trace critical-path`）。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 重叠不成边 | `overlapping_spans_produce_no_parent_edge` | 交叠 Span 只被计数，**不产生任何父子边**（结构性，不是运行期过滤） |
| 禁词非空转 | `the_banned_phrase_check_is_not_vacuous` | 内联禁词断言有真实命中面——防止「扫了个空串」式假绿 |
| 预算必设 | `an_unset_budget_refuses_the_traversal` | 未设 pair 预算直接拒绝遍历，不无界跑 O(n²) |
| 超预算降级 | `an_exhausted_pair_budget_degrades_to_a_declared_partial_result` | 预算耗尽时显式降级并声明 Partial Result，不用 `Ok` 掩盖 |
| 并行不入串行 | `a_parallel_branch_is_not_added_to_the_serial_path` | 并行分支时长**不累加**进关键路径（否则关键路径被灌水） |
| 异步是缺口 | `an_async_handoff_is_marked_as_a_time_gap` | 异步交接处输出为时间缺口，不摊平成一个连续时长 |
| 悬挂不成路 | `a_dangling_parent_span_starts_no_path` | parent 缺失的 Span 不能充当关键路径起点 |
| 缺 end 不猜 | `a_missing_end_time_is_reported_instead_of_guessed` | 无结束时间的 Span 报缺口，不用 start+0 顶替 |
| 钟域不可比 | `incomparable_clock_domains_are_never_counted_as_overlap` | 不同钟域之间**不判交叠**（既不判真也不判假） |
| golden 对账 | `golden_trace.rs::c2_...` + CLI 同名用例 | `GD-P25` 带 focus 实测 **paths 90 / overlap 242 / cross 242 / same 0 / edges_from_overlap 0 / examined 5499 / branching 6 / async_hops 30 / unrooted 6** |

## 4. 测试数据版本

`tests/golden/trace/GD-P25-jdk21-otlp-json-spans.yaml`（C2 段）；`--focus housekeeping` 是触发 overlap 枚举的必要条件（无 focus 时不枚举，见 §7）；`GD-P26~P29` 参与交叉面 `GD-P26-GD-P28-GD-P29-cross-arm.yaml`。

## 5. 测试环境

Darwin 26.7.3 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`；CLI `jpa trace critical-path --file … --focus … --max-hops …` 实跑出数（退出码 17 `PARTIAL_SUCCESS`）。

## 6. 性能数据

pair 枚举 O(n²) 且受预算闸门控制：`examined = 5499` 对 / `overlap = 242`（180 Span，带 focus）为**实测数**；`an_exhausted_pair_budget_degrades_to_a_declared_partial_result` 钉住小预算路径。更大规模无曲线（同 D-90 族）。

## 7. 已知限制

1. **`focus = None` 时完全不枚举重叠**：此时 `overlap_pairs == 0` 表示「未枚举」而不是「无重叠」。这是刻意的性能取舍，已在用例注释与报告 notes 里写明；黑盒对无 focus 路径只断 `overlap_pairs == 0` 并附该解释。
2. 关键路径只走 Span 时间维，不混合 JFR 方法自时长（无该通道）。
3. 无真实多主机时钟偏移样本，钟域不可比判定只有构造用例。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。「重叠≠因果」在库内（结构无路径 + 禁词非空转）、golden（242→0）、CLI 黑盒三处同时成立，且规模与降级路径都有实测；满足 §16.3 第 5/6/7 条。零新增外部依赖。
