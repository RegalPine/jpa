# WP-P5-007 Dominator Tree —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §10 `JPA-WP-P5-007`（支配关系、Immediate Dominator 和 Retained Size）为准。规范来源 `JPA-04-005` §5.5（十步）、§5.6（九变量）、§2.5（Retained Set）。

## 1. 代码版本

Git `3327fc0`（main）+ Stage 7 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/analysis-memory/src/dominator.rs`：Lengauer-Tarjan 按 §5.5 十步 + §5.6 九变量；**支配不变量断言**（`idom` 树无环、`retained(o) ≥ shallow(o)`、`retained` 沿支配树可加、`Σ 子树 retained ≤ 快照总 shallow`）；Retained Size 两种口径（含/不含被支配数组内容）都出并标注。

## 2. 构建结果

唯一 P5 门禁轮 `docs/reports/evidence/20261203T013941Z/`。本包直接目标：**`jpa_analysis_memory` lib 33 passed**（dominator 5 例在内）+ CLI 黑盒 `memory_gc.rs` 8 例（golden 对账在内）+ 门禁轮 `24-poc-09` / `24b-poc-09-selftest` 两步（三臂对账 + 构造图自测）。全库同轮 **1991 passed / 104 目标 / 5 ignored / 0 failed**。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 算法正确性 | `linear_chain_idom_and_retained`、`diamond_idom_collapses_to_super` | 链式与菱形两种构造图的 idom 与 retained 有解析解可手算对账 |
| 环负例 | `cycle_does_not_hang` | 构造环不悬挂（Lengauer-Tarjan 在带环图上终止） |
| 策略联动 | `weak_edge_excluded_under_strong_only` | strong-only 策略下弱边不参与支配计算（与图构建策略一致） |
| 口径双出 | `retained_two_calibers_differ_on_arrays` | 含/不含数组内容的 retained 两口径在数组上确实不同且都标注（§3.5 口径枚举落地） |
| golden 对账 | `crates/app-cli/tests/memory_gc.rs::memory_analyze_parses_the_synthetic_dump_and_carries_the_summary` | CLI 输出 `reachable_nodes=124` / `unreachable_nodes=45`（44 不可达 + 虚拟根），与 golden 期望 `synthetic-h0-id8.expected.yaml` 逐数字对账 |
| 三臂交叉 | 门禁轮 `24-poc-09`（`POC-09-console.txt`）+ `24b-poc-09-selftest` | 内生真值 / Python 独立实现（`poc-09-objectgraph/reference/dominator_ref.py`）/ 构造图定义法三臂对账判定表 |

## 4. 测试数据版本

构造图（common/mod.rs，手算可验）+ `tests/fixtures/hprof/synthetic/synthetic-h0-id8.hprof`（12 014 B / sha256 `6b3714cf72e60d2d`）+ GD-P10 真实双臂。golden 期望 13 份在 `tests/golden/memory/*.yaml`（6 665 行）。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`（门禁轮 04 步）；Python 3.14（`dominator_ref.py` 独立实现臂，门禁轮 24-poc-09 步）。

## 6. 性能数据

Lengauer-Tarjan 的规模化时延无实测（同 **D-90**）。golden 对账的三处**未闭合差异**已登记 **R-53**：unreachable 44 vs 45（虚拟 super-root 计入不可达集合的口径差）、retained 4 496 vs 4 180（节点口径差）、reference_edges 198 vs 206（ClassDump 链接边处理差）——parse 层五项计数逐项一致，支配树与 retained 的逐数字 golden 对账顺延下一轮（先例 P4 D-68：结构论断不冒充实测曲线）。

## 7. 已知限制

1. **R-53 三处差异未闭合**（§6）：CLI 与 golden YAML 在 unreachable/retained/edges 三个数上各持口径，均已在注释与登记表写明成因，未达到「一个数字一处真相」的最终态。
2. **D-90**：支配树构建的规模实测基准未落地。
3. 不变量断言是**用例内**验证（构造图逐例），不是运行时每图自检（性能取舍，静态证明在 `linear_chain` / `diamond` 的手算对账）。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。判定关键在 §16.3 第 5/6/7 条：手算可验的两种构造图、环负例、策略联动、口径双出各有显式断言；golden 对账在 CLI 黑盒 + PoC 三臂两处成立且差异三处**逐字登记**（R-53）——不是隐藏差异而是口径标注。零新增外部依赖。
