# WP-P4-009 差分火焰图 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §9 `JPA-WP-P4-009`（实现两个 Profile 之间的热点变化比较）为准。规范来源 `JPA-02-003` §12（差分四态、差异轴、归一化策略）、`JPA-04-003` §9。计划 §Stage 5.0 的关键裁定是：**`ComparabilityVerdict` 等 §12 契约放 `domain`，不放任一 analysis crate 也不放 visualization**——因为它是火焰图差分与方法性能差分的共同输出契约，放任一侧即成 `JPA-09-003` §5.3 禁边。

## 1. 代码版本

Git `f35bc41`（main）+ P4 未提交工作区改动，workspace `0.5.0`。契约侧：`crates/domain/src/profile.rs` 新增 `ComparisonDimension`（:1747）、`ComparabilityVerdict`（:1865，**四态** + `SPEC_LEN = 4`）、`NormalizationStrategy`（:2027）、`ProfileBaseline`（:2296）、`ProfileComparison`（:2474）；同步登记在 `crates/domain/tests/enum_cardinality.rs` 与 `tests/serde_contract.rs`。计算侧：`crates/visualization/src/diff.rs`（1 178 行，lib 内 `diff::` 10 用例）。**入口第一参数强制 `&ComparabilityVerdict`**——非 COMPARABLE 分支连 `DiffTree` 都构造不出来（把「可比性前置」做成类型不可绕过）。

## 2. 构建结果

唯一 P4 门禁轮 `docs/reports/evidence/20261202T054051Z/`。本包直接目标：**`crates/visualization/tests/diff.rs` 17 passed**、`jpa_visualization` lib 中 `diff::` 10 passed、`jpa_domain` lib 195 passed（含 `enum_cardinality` 侧的四态登记）、`tests/enum_cardinality.rs` 19 passed、`tests/serde_contract.rs` 14 passed。出口侧 `crates/app-cli/tests/cpu_analyze.rs` 的 `a_cross_type_diff_refuses_to_emit_numbers` / `a_self_diff_is_comparable_and_yields_zero_deltas` / `requesting_a_diff_without_a_baseline_is_a_contradiction` 与 `tests/report_cpu.rs` 的 `a_refused_diff_is_recorded_as_a_conclusion_without_numbers` 同轮绿。全库同轮 1 843 / 95 / 5 ignored / 0 failed。独立证据：POC-10 §8.1 gate #6（GD-P13→GD-P12 判 NOT_COMPARABLE 并拒出数字）在门禁步骤 22 中 PASS(CONDITIONAL)。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 可比性前置 | `golden_not_comparable_pair_yields_no_numbers_at_all`、`the_second_gate_catches_a_different_weight_basis`、`a_contradicted_verdict_is_refused_even_when_it_says_comparable`、`not_comparable_refuses_the_whole_tree_before_any_number` | 跨 `profile_type` 的差分**一个数字都不出**；第二道门另抓权重基不同（两道门独立）；即使调用方自称 COMPARABLE，被证据反驳时仍拒——verdict 不是通行证而是待核验主张 |
| 四态与分带 | `golden_comparable_self_comparison_has_zero_delta_everywhere`、`added_removed_increased_decreased_unchanged_each_get_a_band`、`increased_direction_follows_the_domain_not_the_caller`、`band_lookup_maps_the_verdict_back_onto_the_tree`、`diff_bands_are_the_five_declared_states` | 自差全零（防「基线处理有偏」）；五带各有节点命中；增/减方向由 domain 决定而不是调用方传入（调用方不能靠翻转参数伪造改善）；分带能反查回树上的节点 |
| 归一化 | `normalization_scales_the_delta_and_keeps_its_denominator`、`a_denominator_without_provenance_is_not_a_denominator`、`scaling_away_a_workload_difference_is_refused`、`a_workload_difference_cannot_be_masked_by_a_duration_denominator`、`normalization_required_without_a_declared_denominator_is_blocked` | 归一化缩放 Δ 但保留分母出处；**无出处的分母不算分母**；「负载不同」不许用时长分母抹平（§12.4 的实质约束）；判 NORMALIZATION_REQUIRED 却没给分母即被拦 |
| 节点匹配 | `matching_policy_decides_whether_a_path_counts_twice`、`symbol_text_matching_lowers_confidence_and_says_why`、`unmatched_nodes_are_never_colored_and_never_read_as_a_regression`、`identity_key_separates_class_loaders_with_the_same_display_name`（flame 侧）、`diff_colors_follow_the_six_states_with_neutral_unmatched`（SVG 侧） | 匹配策略决定同一路径算一次还是两次（可复算）；按符号文本匹配时置信度下调并说明原因；未匹配节点着中性色而**不被读成回归**；同名不同 ClassLoader 不因文本相同而误配 |
| 边界与退化 | `a_zero_baseline_is_shown_as_added_without_a_percentage`、`added_and_removed_come_from_path_presence_not_from_zero`、`an_empty_pair_produces_an_empty_outcome_not_a_crash`、`a_metric_without_values_is_refused_rather_than_zero_filled`、`uncomparable_width_is_never_silently_redrawn` | 基线为零时报「新增」并**拒绝给百分比**（除零不伪装成 ∞ 或 0%）；新增/消失来自路径存在性而非权重为零；空对空出空结论不 panic；指标无值即拒而不是补 0；不可比时 SVG 不悄悄按另一套宽度重画 |
| 确定性 | `the_same_pair_diffes_byte_identically_and_in_a_stable_order`、`svg_is_byte_identical_across_runs` | 同一对 Profile 两次差分逐字节相同且顺序稳定；差分 SVG 亦然 |

## 4. 测试数据版本

判定的正反例来自两套真实 golden 的**跨类型配对**：`tests/golden/profile/GD-P12.yaml`（cpu / 385）× `GD-P13.yaml`（wall / 2350）——`golden_not_comparable_pair_yields_no_numbers_at_all` 直接吃这两份，期望是「无数字」而不是某个数字；`golden_comparable_self_comparison_has_zero_delta_everywhere` 用各自对己。POC-10 §8.1 gate #6 在库外独立复现同一判定（2 条差分判定全命中）。

**Mock/合成数据的角色（§16.3 第 4 条）**：分带/匹配类用例（`matching_policy_*`、`symbol_text_matching_*`）需要精心设计的节点对，确实按名手搭；但它们断言的是**规则映射**（哪种输入落哪一带、置信度是否下调），期望值写在用例里且不来自被测函数返回值。凡是「真实 Profile 之间能不能差」的结论都由 GD-P12×GD-P13 这对真实夹具给出。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-visualization --all-features` + `cargo test --offline -p jpa-domain`。差分是纯函数（无 IO / 无时钟 / 无随机）；`enum_cardinality` 与 `serde_contract` 两个守护测试保证四态枚举不会因新增变体而悄悄改变判据语义。

## 6. 性能数据

同轮日志：`visualization/tests/diff.rs` 17 用例 **0.00 s**、`jpa_visualization` lib 61 用例 **0.01 s**。差分树是双树同深遍历，复杂度随**较小树的节点数**上界；未做全表笛卡尔匹配（匹配按路径键哈希对齐）。大规模差分档本轮**未实测**：POC-10 报告 **§12 第 8 条**已写明它的差分只验判定与拒数（未跑规模档，也未验着色分档），本包的 17 条用例同样不含十万节点对跑。因此「复杂度随较小树节点数上界」只是**结构性论断**（双树同深遍历 + 路径键对齐，无笛卡尔积分支），未取到曲线数字（⇒ 清单偏差 **D-68**）。

## 7. 已知限制

1. **跨数据集的 CLI 差分当前给不出 Δ 树**（⇒ 清单偏差 **D-63**）：`crates/application/src/cpu_service.rs:1690-1735` 的纪律是「**没查到证据的轴一律往严推**」——collapsed 导出物不携带 `JPA-02-003` §13.3 的 CPU / JDK / JVM 参数 / 负载字段，所以两个不同 dataset 比较时会把 `CpuArchitecture` 等九轴全部登记为「未核实」并取最严档 ⇒ `NOT_COMPARABLE`。因此 `--diff baseline` 目前只能给出**结论 + 缺失轴清单**（`a_cross_type_diff_refuses_to_emit_numbers` 即这条路径的用例），而 `--diff window` / `--diff version` 额外缺输入 ⇒ `window_and_version_diffs_report_the_missing_input`。能真出数字的路径两条：同一数据集自差（`a_self_diff_is_comparable_and_yields_zero_deltas`，走 `verified_comparable` 短路）与库层传入已核实 verdict（`jpa_visualization::diff` + `tests/diff.rs` 17 例）。放开产出口需要 JFR 侧环境元数据或新增 `--env-*` 声明旋钮，属下一轮。
2. **`ComparisonDimension` 是 11 轴（§12.3 原文），本轮判定只用其中 10 轴**：`ApplicationVersion` 参与登记但注释明确写了「这常常正是差分的目的，不得因此判不可比」（`profile.rs:1756`）；`CpuCapacity` / `Collector` / `SymbolizationCapability` 等轴在无元数据时只能报「未核实」。`an_undeclared_axis_is_disclosed_as_uncertainty_not_as_a_difference`（WP-P4-012 侧）保证未声明轴报为不确定而不是当作无差异。
3. 差分置信度只到「匹配策略 + 是否符号文本匹配」这一层，未做统计显著性（样本数少时的 Δ 噪声不能靠本包判定）。
4. 内存与 GC 差分复用同一 verdict 契约但**尚无实现**（属 P5）；计划 §Dependencies 已要求两阶段共用同一口径，本轮把契约放 domain 正是为此。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。判定关键在 §16.3 第 5/6/8 条：不可比、除零、空对、无值指标、未匹配、被反驳的 verdict 六类异常路径各有独立用例且都被规定为「拒出数字 / 中性着色 / 显式说明」；关键语义与 `JPA-02-003` §12.3 四态、§12.4 归一化逐条对齐并由枚举基数守护。最硬的一条是类型级：**非 COMPARABLE 时 `DiffTree` 无法被构造**，因此「先出图再补可比性说明」这条最常见的偷懒路径在本包里走不通。
