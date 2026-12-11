# WP-P4-004 CPU Profile 聚合 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §9 `JPA-WP-P4-004`（实现线程、方法、调用栈和时间窗口维度聚合）为准。规范来源 `JPA-02-003` §18（尤其 §18.4 五语义）、`JPA-04-005`。计划 §Stage 3.1/3.2 把「一切求和必须经 `may_sum_with` / `summable_with`，无旁路」定为本包的判定核心。

## 1. 代码版本

Git `f35bc41`（main）+ P4 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/analysis-cpu/`（新建 crate）：`src/aggregate.rs` 1 924 行（四维分片 + `absorb` / `merge` 幺半）、`src/context.rs` 605 行（`AggregationContext` 加性 wrapper）。依赖块只有 `jpa-kernel` + `jpa-domain` + `serde`——**不依赖 storage / data-access / 兄弟 analysis crate**（`JPA-09-003` §5.3 禁边，由架构守护双向钉住）。

## 2. 构建结果

唯一 P4 门禁轮 `docs/reports/evidence/20261202T054051Z/`。本包直接目标：**`jpa_analysis_cpu` lib 61 passed**（其中 `aggregate::` 18、`context::` 10）、`tests/golden_aggregation.rs` 9 passed、`tests/semantics.rs` 20 passed、`tests/resource_budget.rs` 4 passed + 2 ignored。全库同轮 1 843 passed / 95 目标 / 5 ignored / 0 failed（口径见 `JPA-P4-首轮交付物清单` §1.2）。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 求和无旁路 | `first_sample_fixes_the_scope_and_later_semantics_are_refused`、`sample_pointing_at_another_stack_is_refused_not_silently_kept`、`undeclared_weight_is_refused_not_defaulted`、`cpu_and_wall_weights_never_sum_even_in_the_same_unit`、`cross_recording_merge_is_refused` | 首样本钉死聚合 scope，之后换语义即拒而不是分裂成两桶；单位相同但语义不同仍然拒（同 ns 的 CPU 与 wall 不相加）；悬空栈引用是拒绝而非静默保留 |
| 四维分片 | 线程 `thread_name_never_becomes_the_key`；方法 `identity_kinds_are_ordered_by_trust_and_named_keys_carry_class`、`admissible_identity_beats_symbol_name_for_the_key`、`anonymous_key_prefers_the_instruction_pointer`；调用栈 `recursion_counts_total_once_per_stack`、`rows_follow_weight_desc_then_key_asc`；时间窗 `windows_bucket_by_declared_span_and_isolate_indeterminate_times` | 线程名绝不冒充键、身份可信度排序决定取哪个键、无 admissible 身份时退到指令指针并**标为匿名**；时间窗按声明跨度分桶且时间不可定的样本隔离成独立桶（不塞进第一个窗） |
| 幺半与确定性 | `merge_is_order_independent_over_shards`、`merging_aggregations_adopts_the_stricter_key_budget`、`refusal_tally_adds_up_across_merges`、`aggregation_is_deterministic_across_two_identical_passes`、`shard_merge_reproduces_the_single_pass_exactly`、`merge_is_a_commutative_monoid_over_integral_counts` | 分片 fold 与单趟逐数字相同；合并时取更严的键预算（不会被并集放宽）；拒绝计数在合并后仍守恒；分数权重被标为浮点顺序敏感而不是谎称幺半 |
| 守恒 | `self_sum_equals_grand_total`、`empty_stack_and_unweightable_sample_leave_no_cells`、`key_budget_folds_new_keys_into_the_residual_without_losing_weight` | Self 之和 == 总计；被拒样本不留单元格也不被计成 0；超预算的新键折进残差桶而**权重不丢**（`a_residual_key_is_absent_from_the_table_yet_present_in_the_total` 从另一侧证同一件事） |
| 资源上界 | `budget_only_bounds_new_keys_not_existing_ones`、`degradation_is_declared_in_words_and_absent_when_unused`、`shard_counts_one_two_four_eight_never_change_the_numbers`、`a_budget_applied_per_shard_matches_a_single_pass_with_the_same_budget` | 预算只约束新增键（已存在的键继续吸收）；溢写降级是**说出来**的而不是靠行数暗示；1/2/4/8 分片不改数字即「分片不重不漏」的可复算证据 |
| 拒绝可解释 | `every_refusal_explains_itself`、`refusal_variants_are_exhaustive_and_each_explains_itself`、`analysis_layer_refusals_agree_with_domain_verdict`、`sum_may_sum_with_delegates_to_the_scope_verdict` | 分析层的每条拒绝都与 domain 的 `may_sum_with` 裁决同值——本层不自己发明第二套可加性判据 |

## 4. 测试数据版本

期望值唯一出处是 `tests/golden/profile/GD-P12.yaml`（2 567 B）与 `GD-P13.yaml`（1 606 B），由 `tests/fixtures/scripts/verify.sh` 的 `compute_metrics` 以与解析器无关的算法生成；输入字节是 `tests/fixtures/profile/GD-P12-jdk21-macos-aarch64-cpu/raw/cpu.collapsed`（860 B / 17 行）与 `GD-P13-…-wall/raw/wallclock.collapsed`（152 B / 7 行），`INDEX.csv` 的 `expected_summary` 为 `17 / 385 / 50` 与 `7 / 2350 / 3`。

**Mock/合成数据的角色（`JPA-09-002` §16.3 第 4/5 条）**：`the_two_goldens_use_disjoint_frame_namespaces_so_wall_never_merges_with_cpu` 用两个 golden 的帧名空间互斥来证明「CPU 与 wall 不混聚」在真实字节上成立，而不是靠用例里手搭两个同名帧。分片与预算类用例（`resource_budget.rs`）确实用程序化生成的样本，但断言对象是「数字不因分片改变」这一代数性质，其绝对值仍由 GD-P12/P13 golden 锚定。

## 5. 测试环境

Darwin 25.6.0 arm64（8 逻辑核 / 16 GiB）；rustc 1.99.1；`cargo test --offline -p jpa-analysis-cpu --all-features`。聚合是纯函数（无 IO、无时钟、无随机），因此结论与机器无关；资源峰值档（2 项 `#[ignore]`）需独占机器与 release 档，由 `scripts/baseline.sh` 调。

## 6. 性能数据

同轮日志：`jpa_analysis_cpu` lib 61 用例 **0.00 s**、`golden_aggregation.rs` 9 用例 **0.01 s**、`semantics.rs` 20 用例 **0.00 s**、`quality_profile.rs` 20 用例 **0.00 s**、`resource_budget.rs` 4 用例 + **2 ignored** **0.01 s**。内存峰值断言（峰值随**键基数**而非样本数增长）不在常规门禁轮里跑：`the_peak_follows_key_cardinality_and_not_the_sample_count` 与 `a_key_budget_caps_the_peak_and_says_so` 属 `#[ignore]` 档，由 `scripts/baseline.sh --only cpu` 以 **release 档**实跑，读数已归档在 `docs/reports/baseline/raw/20261202T003807Z/cpu-key-budget.log`（汇总与引用口径见清单 **§6**）：2 000 键 → **1 360 272 B**，同一批键把样本数 ×100 → **字节数完全相同 1 360 272 B**，20 000 键 → **13 536 272 B**；键预算 1 000 时格子从 20 000 压到 **1 000**（8 210 832 B → 684 000 B）并输出 `PARTIAL` 完整性声明而不是静默给出一个看起来正常的表。读数的语义限制必须说清：`CountingGlobalAllocator::peak_bytes()` 是**进程级单调高水位**，两条用例同进程跑，因此第二组的「峰值 39 509 673 B」含第一组的残留，**只能用于「不超预算」方向断言，不能当作本用例独立峰值**；能站住的是「同键 ×100 样本 → 分配字节数逐字节相同」这条。PoC 侧的对应结论在 POC-10 报告 **§10.4**（聚合输出 O(键) 与进程 RSS O(样本) 并存）与 **§11**（资源消耗），不是本文首轮误引的「§13.6」（该报告无此节）。

## 7. 已知限制

1. **本轮不并行**（⇒ 清单偏差 **D-57**）：`crates/application/src/cpu_service.rs:20-26` 明写「本轮不并行」并给出 POC-08 §9.1 依据（并行只在键基数足够大时有收益）。入口形状已备好（`absorb` + `merge` 幺半，投 `task::CpuPool` 再 fold 即可），`JPA-09-005` §4.5 DoD 第 4 条因此只**部分达成**；分片正确性由 §3 的 `shard_*` 两条用例在库层钉住。
2. **并行度修订建议未提交**（⇒ 清单偏差 **D-58**）：计划 §Stage 3 要求「默认并行度取 `min(4, 逻辑核/2)`，绝不沿用 `task/src/concurrency.rs:119` 的 `max = available_parallelism()`」。口径已写进 `analysis-cpu/src/aggregate.rs:16` 与 `lib.rs:9` 的模块文档，但 `ConcurrencyLimits::default()` 本身未改（它服务的是既有导入路径，本轮改它会带 P3 回归面）。
3. **时间窗分桶依赖声明跨度**：`windows_bucket_by_declared_span_and_isolate_indeterminate_times` 只证明「有声明时正确分桶 + 不可定时隔离」；未声明跨度的 Profile 不出时间维（不是出错的桶）。
4. 键预算的「溢写」是**折进残差桶**而非落盘中转；真正的磁盘溢写属后续轮（当前设计在键基数上给硬上界并声明降级）。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。判定关键在 §16.3 第 3/5/6 条：可加性拒绝路径有 20 条独立负例（`semantics.rs`）且每条自带解释文案，跨 Recording / 跨语义 / 跨单位 / 累计计数器四类硬禁令全部在类型入口上被堵（不是文档约定）；守恒断言（Self 之和 == 总计、拒绝计数合并后仍加得起来）使「拒了但没记账」不可能通过。§7 第 1 条的不并行是范围裁定而非缺陷掩盖——它同时被写进清单偏差而不只留在这里。
