# WP-P4-005 Self / Total 指标计算 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §9 `JPA-WP-P4-005`（实现 Self Weight、Total Weight、估计时间和占比计算）为准。规范来源 `JPA-02-003` §9.4（指标口径表）、§18.4（Sample Count ≠ 调用次数 ≠ 时间）。计划 §Stage 3.3 定的硬要求是「口径直接引用 `ProfileMetric::caveat()` 不重写文案」+「归一化：同路径 + 同 `Frame::identity_is_admissible` 才合并」+「断言 Self+Σ子Self==Total」。

## 1. 代码版本

Git `f35bc41`（main）+ P4 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/analysis-cpu/src/metric.rs`（1 141 行）。指标枚举不自建：全部落在 `crates/domain/src/profile.rs:1626` 的 `ProfileMetric`（**10** 个变体，含 `SelfWeight`/`TotalWeight`/`SelfCpuTime`/`TotalCpuTime`/`SelfWallTime`/`TotalWallTime`，基数由 `crates/domain/tests/enum_cardinality.rs` 登记），口径文案是 `ProfileMetric::caveat()` 的原文转引（`metric.rs:13-14` 明确写了「本模块任何地方都不出现第二条口径文案」）。

## 2. 构建结果

唯一 P4 门禁轮 `docs/reports/evidence/20261202T054051Z/`。本包直接目标：**`jpa_analysis_cpu` lib 中 `metric::` 11 passed**（该 lib 同轮合计 61）、`tests/golden_aggregation.rs` 9 passed（本包依赖其中 `gd_p12_tree_identity_holds_on_every_node`、`percentages_and_metrics_follow_the_declared_denominator`）、`tests/semantics.rs` 20 passed、`tests/resource_budget.rs` 4 passed + 2 ignored。产品出口 `crates/app-cli/tests/cpu_analyze.rs` 16 passed 同轮绿。全库同轮 1 843 / 95 / 5 ignored / 0 failed。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| Self/Total 守恒 | `gd_p12_tree_identity_holds_on_every_node`（golden）、`tree_matches_the_flat_rollup_number_for_number`、`self_sum_equals_grand_total` | 树上每个节点满足 Total == Self + Σ子 Total，且树口径与扁平汇总逐数字相同——两套算法不可能各自悄悄错 |
| 递归与重入 | `recursion_collapses_to_one_visit_per_stack`、`leaf_reentering_an_ancestor_is_counted_not_silently_broken`、`walk_is_depth_first_and_deterministic` | 递归栈上 Total 只计一次（不随深度虚增）；叶子重新进入祖先链是被计数的合法形态而不是被截断；遍历顺序深度优先且可复现 |
| 占比分母 | `percentages_and_metrics_follow_the_declared_denominator`（golden）、`shares_are_computed_against_the_declared_denominator`、`zero_denominator_yields_na_not_zero_percent`、`contradictory_rows_are_flagged_not_emitted_silently` | 分母是**声明**出来的而不是取第一个非零值；分母为 0 出 `n/a` 而**不是** `0.00%`；行内数字互相矛盾时报为矛盾行而不是静默输出一条 |
| 估计时间 | `time_semantics_selects_the_right_metric_pair`、`time_semantics_are_named_by_semantics_not_by_the_unit`（semantics）、`sample_counts_are_never_reported_as_time`（semantics） | `WeightSemantics::CpuTimeEstimate` → `SelfCpuTime/TotalCpuTime`、`WallTimeEstimate` → `SelfWallTime/TotalWallTime`；`SampleCount` 语义即使单位是 ns 也只出 `SelfWeight/TotalWeight`（「计数语义绝不能自称时间指标」）；`ContentionTimeEstimate` 因 §9.4 无对应指标而**既不猜 CPU 也不猜 wall** |
| 口径忠实 | `caveat_text_is_always_the_domain_original`、`identity_kind_is_carried_onto_the_walk_row` | 每个指标的 caveat 与 domain 原文逐字相等（`metric.rs:971` 对全变体遍历 `assert_eq!(probe.caveat(), metric.caveat())`）；帧身份类别随行输出，读者能看出这行是按哪种可信度的身份算的 |
| 跨轮一致 | `aggregation_is_deterministic_across_two_identical_passes`（golden）、`shard_merge_reproduces_the_single_pass_exactly`（golden）、`trees_fold_to_the_same_shape_as_a_single_pass`、`nan_and_negative_weights_never_reach_a_total`（semantics） | 两次同输入逐数字相同；分片 fold 与单趟相同；分片树折叠后与单趟同形；NaN / 负权重根本进不了 Total |

## 4. 测试数据版本

数值唯一出处仍是 `tests/golden/profile/GD-P12.yaml` / `GD-P13.yaml`（本包不新增期望值，避免「用被测函数算一遍当期望」）。GD-P12 是 cpu 语义臂（17 栈 / 权重合计 385 / 最深 50），GD-P13 是 wall 语义臂（7 / 2350 / 3）——两套 golden 让「同一个 `weight_metrics_for` 在两种时间语义下选不同指标对」有独立数据支撑，而不是只有构造用例。

**Mock/合成数据的角色（§16.3 第 4/5 条）**：`metric.rs` 的单测里确有手搭的两三层树，但每一层都同时被 golden 用例在真实字节上重算；`time_semantics_selects_the_right_metric_pair` 是纯映射断言（输入是枚举值不是数据），不存在「拿构造对象冒充真实格式」的位置——真实格式那一侧由 GD-P12/P13 承担。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-analysis-cpu --all-features`。指标计算是纯函数（无 IO / 无时钟），跨机可复现；占比是 f64 但输出走固定两位小数格式化，`weight_formatting_is_stable_for_integers_and_fractions`（visualization 侧）钉住文本稳定。

## 6. 性能数据

同轮日志：`metric::` 11 用例合计在 `jpa_analysis_cpu` lib 的 **0.00 s** 内、`golden_aggregation.rs` **0.01 s**。深度遍历是单趟 DFS + 常量内存栈，无全排序；1k/10k/100k/1M 四档曲线只在 **POC-10 报告 §8.5**（建树 8.2 → 1 178.1 ms、布局 0.5 → 198.6 ms）里供参考，且那一档量的是 PoC 自己那套建树/遍历，**不是本包 `metric.rs` 的吞吐**；产品侧的内存上界实测属 `tests/resource_budget.rs`（`#[ignore]`，由 `scripts/baseline.sh --only cpu` 跑）。本包因此不提供吞吐数字。

## 7. 已知限制

1. **不做 count × 采样周期的时间估算**（⇒ 清单偏差 **D-59**）：官方文本里的「估计时间」由权重的时间语义承载（`CpuTimeEstimate` / `WallTimeEstimate`），采集器只给计数时**只出计数**并带 `SampleCount` 的 caveat。这是 `JPA-02-003` §18.4 的直接推论（Sample Count ≠ 时间），不是漏实现；不同采样周期之间连原始 count 都不比（`different_sampling_periods_do_not_compare_raw_counts`）。
2. **`InvocationCount` 无值**：需要独立计数证据，Profile 采样给不出。`invocation_count_has_no_values_in_a_flame_graph`（visualization 侧）与 `count_rank_switches_both_metric_and_basis`（hotspot 侧）共同保证「被问到时回答没有，而不是用样本数冒充」。
3. 占比的可信度上限随质量结论走：本包只保证「分母是声明的、n/a 不是 0」，不为被拒样本的可加性负责（那是 WP-P4-004 的 scope）。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。判定关键在 §16.3 第 5/7/8 条：零分母/NaN/负权重/矛盾行四类异常路径各有独立断言且输出形态被指定（`n/a` / 被拒 / 标为矛盾），不存在只验正常路径；每条数字都能回指 golden 表里的一个键（可追溯）；口径文案由 `assert_eq!` 与 domain 原文双向锁定（`metric.rs:971` 全变体遍历），故「关键语义与领域规范不一致」在本包上是被断言而不是被约定防住的。
