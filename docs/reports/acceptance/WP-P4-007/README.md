# WP-P4-007 火焰图数据模型 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §9 `JPA-WP-P4-007`（实现栈聚合树和可视化数据结构）为准。规范来源 `JPA-04-003` §5（数据结构）/§6（栈归并建树）/§7-§8（宽度、单位、排序、视口）、`JPA-09-003` §4.7（可视化数据模型**不直接依赖 egui Widget**）。计划 §Stage 5.1 的裁定是「模型 + 布局 + 导出全在 visualization，egui 绘制仅在 app-desktop」——这正是为了 CLI 能复用树模型（§Rejected Alternatives 第 3 条）。

## 1. 代码版本

Git `f35bc41`（main）+ P4 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/visualization/`（新建 crate `jpa-visualization`，5 614 行）：`src/flame.rs` 1 847（`FlameGraphDataset` / `FlameNode` / 建树 / 折叠）、`src/layout.rs` 1 018（宽度、视口、命中测试）、`src/export/{mod.rs 349, json.rs 654, svg.rs 436}`（纯字符串生成）、`src/lib.rs` 132。依赖只有 `jpa-kernel` + `jpa-domain` + `serde`；**零 egui**，由 `tests::crate_is_egui_free` 断言 + 架构守护 `parser_and_analysis_crates_may_not_reach_the_entry_points`（filter 已显式加 `name == "jpa-visualization"`）双向钉住。

## 2. 构建结果

唯一 P4 门禁轮 `docs/reports/evidence/20261202T054051Z/`。本包直接目标：**`jpa_visualization` lib 61 passed**（`flame::` 15 / `layout::` 13 / `export::` 20 / `tests::` 3）、`tests/tree.rs` 12 passed、`tests/weights.rs` 10 passed、`tests/layout.rs` 11 passed、`tests/diff.rs` 17 passed。出口侧 `crates/app-cli/tests/cpu_analyze.rs` 的 `flame_graph_exports_land_on_disk_without_losing_nodes` 同轮 PASS。全库同轮 1 843 / 95 / 5 ignored / 0 failed。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 栈归并建树 | `stacks_sharing_a_prefix_merge_into_one_branch`、`recursive_identity_counts_total_once_and_keeps_two_nodes`、`parent_child_gap_reports_self_weight_and_is_never_silently_fixed`、`name_only_java_frame_falls_back_to_anonymous_and_is_flagged`、`identity_key_separates_class_loaders_with_the_same_display_name` | 共享前缀归并成一条枝；递归身份在同一栈上 Total 只计一次但**保留两个节点**（形状不被抹平）；父子权重差不可能被「悄悄修平」，缺 Self 即报告；仅类名+方法名不配当身份，退到匿名并打标；同名不同 ClassLoader 是两个节点 |
| 权重守恒 | `golden_tree_neither_invents_nor_drops_weight`、`parent_total_always_covers_its_children_and_deep_chains_stay_deep`、`every_golden_frame_number_is_reproduced_by_the_tree`、`folded_output_round_trips_back_to_the_same_weights`、`a_refused_weight_leaves_no_trace_in_the_tree` | 树既不多造也不丢权重；每个 golden 帧数字都被树复现；折叠输出反解回同样的权重（往返）；被拒权重在树里**不留痕**（不会先塞进去再靠标记排除） |
| 宽度与单位 | `a_count_only_dataset_refuses_to_produce_any_width`、`widths_are_proportional_to_total_weight`、`zero_weight_nodes_are_kept_counted_and_take_no_width`、`declared_estimate_is_a_width_with_its_own_basis_text`、`legend_discloses_unit_semantics_and_profile_type_together` | count-only 数据集**拒绝给宽度**（§13.4「宽度=聚合权重或声明的估计值」的反面被堵）；零权重节点保留计数但占 0 宽；估计宽度自带依据文案；图例同时披露单位 / 语义 / profile_type 三件事 |
| 布局确定性 | `the_same_input_layouts_byte_for_byte_twice`、`tied_weights_stay_in_the_same_order_across_rebuilds`、`source_order_is_a_different_and_also_stable_choice`、`layout_refuses_an_unusable_canvas_or_root`、`golden_fixture_lays_out_without_geometry_violations` | 同输入两次逐字节相同；同权重 tie 的次序跨重建稳定；另一种排序策略也稳定（不是随机切换）；画布/根非法即拒；真实夹具布局无几何违例（父子覆盖、越界、负宽） |
| 像素聚合与视口 | `pixel_aggregation_hides_rects_but_never_touches_the_analysis`、`depth_limit_and_collapse_hide_their_whole_subtree`、`viewport_culling_returns_a_stable_ordered_subset`、`hit_test_prefers_the_deepest_covering_rect`、`pixel_threshold_is_positive_so_aggregation_terminates` | **渲染降级不丢分析数据**（计划 §Stage 5.1 明写的验证点）：聚合只藏矩形，权重树不动；深度限制/折叠整子树隐藏并记账；视口裁剪返回稳定有序子集；命中测试取最深覆盖矩形；阈值为正保证聚合可终止 |
| 导出 | `json_preserves_the_seven_declared_elements`、`json_without_layout_still_lists_every_node`、`csv_keeps_every_node_even_when_the_layout_hid_it`、`narrow_nodes_keep_geometry_but_drop_text`、`svg_is_byte_identical_across_runs`、`escaping_never_produces_invalid_json`、`xml_special_characters_cannot_break_the_document`、`every_declared_format_has_a_stated_status` | JSON 七要素齐备且无布局时仍列全节点；CSV 不因布局隐藏而删行；窄节点保留几何只丢文字；SVG/JSON/CSV 跨轮逐字节相同；注入 `"`/`&`/`<` 不产生非法文档；每种声明格式都带状态（未支持的不能说成已支持） |

## 4. 测试数据版本

建树与权重的期望值同样只取 `tests/golden/profile/GD-P12.yaml` / `GD-P13.yaml`（`every_golden_frame_number_is_reproduced_by_the_tree` 直接读 golden 表逐帧对账，`golden_fixture_lays_out_without_geometry_violations` 拿 GD 数据跑完整布局）。字节稳定类断言**不落快照文件**：做法是同一次调用内渲染两遍再 `assert_eq!`（例 `export/svg.rs:359`），工作区未引入 `insta` 等快照依赖——避开把「上一轮的输出」当期望的陷阱（P3 清单 D-36 同族教训）。

**Mock/合成数据的角色（§16.3 第 4 条）**：`geometry_checks_reject_a_hand_broken_rect` 与 `layout_refuses_an_unusable_canvas_or_root` 故意手搭坏数据，用途是证明几何校验有牙（不是拿坏数据冒充真实格式）；凡是「模型是否正确反映 Profile」的结论一律由 GD-P12/P13 golden 侧用例给出。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-visualization --all-features`。布局与导出是纯输入输出（无 IO、无时钟、无字体度量），因此「逐字节相同」在本机与 CI 上等价；真机字体/像素级验证属 app-desktop（WP-P4-008）。

## 6. 性能数据

同轮日志：`jpa_visualization` lib 61 用例 **0.01 s**、`tree.rs` **0.00 s**、`weights.rs` **0.00 s**、`layout.rs` **0.00 s**、`diff.rs` **0.00 s**。节点数上界由像素聚合策略给出（≈ 像素宽 / 阈值 × 深度带）；「十万级帧的帧时与总节点数解耦」这一定量结论在 **POC-10 报告 §8.5**（1k/10k/100k/1M 四档：出图 868 / 2 704 / 4 695 / 4 958，最差帧 0.22 ms）与其 **§15 第 3 条**，不在本包重测——本包只保证该结论可迁移所依赖的不变量：布局只读输入树、降级只发生在矩形层，且 `WeightAccounting::is_conserved()`（`layout.rs:229`，恒等式为 `laid_out_self + aggregated_self + hidden_self == root_total`）与 `drawn / undrawn` 两笔账在折叠与否都成立。

## 7. 已知限制

1. **导出布局不做像素聚合**（⇒ 清单偏差 **D-62**）：`cpu_service.rs:20-26` 明写两套布局——`viewport` 套描述「UI 会画什么」，`export` 套落进文件（`json_without_layout_still_lists_every_node` / `csv_keeps_every_node_even_when_the_layout_hid_it` 是这条裁定的正面证据）。代价是超大 Profile 的 JSON/SVG 文件尺寸随节点数线性增长。
2. **SVG 不做文本度量**：`label_truncation_never_loses_the_identity` 只保证截断后身份可辨，宽度按字符数估算；真正的字形测量属 egui 侧（WP-P4-008）。
3. `invocation_count_has_no_values_in_a_flame_graph` 表明火焰图上的「调用次数」维度**没有值**——模型允许携带该指标名但必须报「无值」，不提供伪宽度。
4. `diff.rs`（差分计算部分）的结论属 WP-P4-009，本包不重复计。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。判定关键在 §16.3 第 5/6/8 条：坏画布、坏矩形、非法转义、count-only 求宽度、坏 UTF 场景各有独立负例；「渲染降级不丢分析数据」被做成断言而不是注释；宽度语义与 `JPA-04-003` §7/§8、`JPA-02-003` §18.4 的一致性由 golden 逐帧对账 + `crate_is_egui_free` + 架构守护纳管三处钉住，且本包与 app-desktop 的边界（谁负责像素）在 §1 与 §7 第 2 条里写清。
