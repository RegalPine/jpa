# WP-P4-006 CPU 热点分析 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §9 `JPA-WP-P4-006`（实现热点线程、方法、类和调用栈分析）为准。规范来源 `JPA-02-003` §9.4（口径）、§18.4（Sample Count ≠ 调用次数）；计划 §Stage 3.4 定的两条硬要求是「四轴 Top-N 用固定堆选择，避免全排序」与「占比分母显式声明 + 输出带 `caveat()`」。

## 1. 代码版本

Git `f35bc41`（main）+ P4 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/analysis-cpu/src/hotspot.rs`（1 660 行，四轴 + `Hotspots` 汇总出口）。产品出口三处同轮：`crates/application/src/cpu_service.rs`（1 883 行，读回 dataset→samples/stacks→分析）、`crates/app-cli/src/main.rs` 的 `jpa cpu analyze`、`crates/application/src/report/cpu.rs`（950 行）。热点表不另建指标枚举，仍取 `domain::profile::ProfileMetric`。

## 2. 构建结果

唯一 P4 门禁轮 `docs/reports/evidence/20261202T054051Z/`。本包直接目标：**`jpa_analysis_cpu` lib 中 `hotspot::` 20 passed**（该 lib 同轮合计 61）、`tests/golden_aggregation.rs` 的 `hotspot_axes_agree_with_the_golden_totals`、`tests/resource_budget.rs` 的 `degradation_flows_out_to_the_hotspot_exit_and_names_the_axis`；出口层 **`crates/app-cli/tests/cpu_analyze.rs` 16 passed（1.79 s）**、`tests/report_cpu.rs` 6 passed（0.21 s）。全库同轮 1 843 / 95 / 5 ignored / 0 failed。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| Top-N 选择 | `heap_matches_a_full_sort`、`top_n_flags_truncation_and_dropped_count`、`zero_limit_keeps_nothing_but_still_reports_candidates`、`ties_break_by_label_ascending`、`empty_limit_and_empty_aggregation_do_not_panic` | 固定堆结果与全排序**逐条相同**（截顶不是近似）；截断被显式报出并带被丢条数；`--top 0` 不出行但仍报候选数（区别于「没有热点」）；同权重按键升序，跨轮可复现 |
| 四轴语义 | 线程 `thread_axis_uses_identity_and_discloses_missing_attribution`；方法 `method_axis_ranks_on_self_not_total`、`name_only_method_keys_are_marked_as_such`；类 `class_axis_folds_methods_and_flags_double_counting`；调用栈 `path_axis_labels_carry_root_to_node_chain`、`raw_stack_axis_lists_distinct_stacks_for_conservation_checks` | 方法轴按 **Self** 排而不是 Total（否则根方法永远第一）；类轴折叠方法时标出双计风险；栈轴标签是从根到节点的完整链，且「去重栈表」与「树」两侧可互相守恒对账；线程轴用身份并在归属缺失时说出来 |
| 排名口径 | `default_rank_differs_per_axis`、`count_rank_switches_both_metric_and_basis`、`rank_metric_follows_weight_semantics`、`declared_denominator_is_carried_into_every_entry`、`zero_denominator_yields_na_not_zero_percent` | 每轴默认排名不同（不是四份复制）；切到计数排名时指标与基**同时**切换；时间语义决定用哪对指标；分母随每条结果携带，读者不需要回到上文找定义 |
| 口径与诚实 | `caveat_and_metric_text_come_from_domain_verbatim`、`refusals_make_results_partial`、`weight_is_exact_flows_down_to_entries`、`hotspots_bundle_exposes_every_axis_and_totals` | caveat 原文转引 domain；有被拒样本时结果是 **Partial** 而不是干净表；精确权重（整数）不被降级成浮点；汇总出口一次给出四轴 + 总计 |
| 端到端逐数字 | `the_declared_cpu_analysis_matches_the_golden_frame_table`、`analysis_output_is_reproducible_across_processes`、`the_text_rendering_carries_the_caveat_and_provenance_lines`（均 CLI） | 从 CLI 进程出来的帧表与 golden 表逐数字相同；两个独立进程输出相同（跨进程确定性，不只是同进程两次）；文本渲染带口径行与来源追溯行 |
| 出口异常 | `unsupported_option_values_exit_two_and_list_the_admissible_set`、`an_unregistered_dataset_id_exits_four_rather_than_twelve`、`a_non_profile_dataset_exits_twelve_and_says_which_type_it_is`、`without_a_declared_unit_no_sample_is_absorbed`、`a_key_budget_overflow_degrades_instead_of_growing_unbounded` | 参数值非法退 2 并列出可取值集合（不是只报解析错）；dataset 不存在退 4、类型不对退 12 且说明实际类型；未声明单位时**一个样本都不吸收**（而不是默认成 CPU）；键预算溢出走声明降级而不是内存无界 |

## 4. 测试数据版本

热点数字的唯一出处是 `tests/golden/profile/GD-P12.yaml` / `GD-P13.yaml`；CLI 侧输入是磁盘上的 `tests/fixtures/profile/GD-P12-*/raw/cpu.collapsed`（860 B / sha256 `366eb413…`）经真实导入流程入库后的 dataset id，断言按 `INDEX.csv` 的 `expected_summary`（17 / 385 / 50）对账。

**Mock/合成数据的角色（§16.3 第 4 条）**：`cpu_analyze.rs` 走的是 `assert_cmd` 真子进程 + 真 SQLite + 真夹具文件，不存在替身 CLI；`heap_matches_a_full_sort` 用的是程序化权重分布，但其断言对象是「与全排序等价」这一算法性质，绝对值仍归 golden 表管。

## 5. 测试环境

Darwin 25.6.0 arm64（8 逻辑核）；rustc 1.99.1；`cargo test --offline -p jpa-analysis-cpu --all-features` 与 `cargo test --offline -p jpa-app-cli --test cpu_analyze`。CLI 用例是真进程启动，因此耗时随编译产物冷启动浮动（同轮 1.79 s / 16 例）。

## 6. 性能数据

同轮日志：`hotspot::` 20 用例在 `jpa_analysis_cpu` lib 的 **0.00 s** 内；`cpu_analyze.rs` **1.79 s**、`report_cpu.rs` **0.21 s**、`entity_store.rs` **0.30 s**（本包出口的邻近开销参考）。四轴 Top-N 是 O(n log N) 固定堆、堆大小 = N 而非候选数。**1M 样本级曲线本轮未取得**：POC-10 报告的最大档只到 1 000 键 × 100 000 样本（**§10.4** 的 RSS 表，且那只覆盖聚合吸收而不含 Top-N 建堆），产品侧 `tests/resource_budget.rs`（`#[ignore]`，release 实测读数见 `docs/reports/baseline/raw/20261202T003807Z/` 与清单 **§6**）同样不含 1M 样本档。本包因此只声明堆大小与选取算法的可证伪性（`heap_matches_a_full_sort`），不声明大样本吞吐。

## 7. 已知限制

1. **出口未并行**（⇒ 清单偏差 **D-57**，与 WP-P4-004 §7 第 1 条同源）：`jpa cpu analyze` 目前是单趟吸收 + 四轴建堆。分片代数性质已在库层证明，产品路径未启用。
2. **类轴的「双计」只是声明不是消除**：一个方法被多个类折叠时，`class_axis_folds_methods_and_flags_double_counting` 要求显式标记，但类归属本身依赖符号化质量（未解析帧进不了类桶，会留在残差里）。
3. 线程轴在**未声明 `-t` 前缀**时线程归属为 `UNDECIDED`（继承 WP-P4-002 §7 第 2 条与偏差 **D-56**），此时线程热点表可能只有一行「未归属」——这是数据事实不是聚合缺陷，`thread_axis_uses_identity_and_discloses_missing_attribution` 保证它被说出来。
4. `--diff` 不在本包结论里（属 WP-P4-009 / 012，且见偏差 **D-63**）。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。判定关键在 §16.3 第 5/6/8 条：四轴每轴既有语义正例（排名依据、标签形态）又有独立负例（非法参数、类型错、dataset 不存在、无声明、溢出降级），退出码分档被显式断言而不是统一非零；截断/丢弃/部分结果三处「可能被藏起来」的位置都有名字。热点表逐数字对 golden 而不是对上一轮快照，因此不会出现「基线漂移即视为通过」。
