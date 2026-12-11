# WP-P3-005 JFR 时间线 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §8 `JPA-WP-P3-005`（实现事件排序、过滤、分组和时间范围查询）为准，本轮按计划 §8 把「排序/过滤/分组/时间范围查询」展开为可验收清单：时间线查询、跨 chunk 时间单调、窗口过滤与边界语义、预算/取消/截断、结果可回溯。规范来源 `JPA-02-011`（时间与关联语义）、`JPA-02-008`、`JPA-07-005` §24.2。

## 1. 代码版本

Git `25ce913` + Stage B 未提交工作区改动。workspace `0.5.0`。实现位于 `crates/query/src/timeline.rs`（`TimelineQuery` / `TimelineOutcome`，含 `window_edge_rounding` 计数字段）、`crates/query/src/{request,correlation}.rs`、`crates/query/src/limits.rs`；消费 `crates/data-access` 落库后的 chunk epoch 窗口与事件索引。

## 2. 构建结果

唯一 Stage B 门禁轮 `docs/reports/evidence/20261201T095850Z/` 全 PASS。本包直接目标：**`jpa_query` lib 41 passed**、**`tests/timeline.rs` 6 passed**、`tests/limits.rs` 17、`tests/cross_source.rs` 16；全库定稿 1 403 passed / 74 目标 / 3 ignored / 0 failed。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 跨 chunk 单调 | `timeline_is_monotonic_across_chunks`、`chunk_boundaries_neither_duplicate_nor_drop_events`、`chunk_rows_become_epoch_windows_and_nothing_else`、`chunk_index_comes_from_the_record_and_missing_stays_missing` | 两份真实录制拼接成多 chunk 证据源；单调性跨 chunk 成立；边界处既不重复也不丢；chunk 序号取自记录本身，缺失就保持缺失（不用行号补） |
| 时间语义 | `event_times_agree_with_the_chunk_epoch_windows`、`the_millisecond_truncation_tolerance_is_bookkept_rather_than_forgiven`、`points_outside_their_chunk_window_are_reported_on_the_side_they_break`、`inversions_are_counted_relative_to_the_requested_direction` | 事件时刻与 chunk epoch 窗口对账；**窗口越界 1 ms 截断容差走记账（`window_edge_rounding`）而不是判越界、也不是静默放过**（⇒ 清单记账项）；乱序计数相对请求方向 |
| 分组与标签 | `grouping_and_category_filters_account_for_every_point`、`grouping_keys_are_stable_labels_and_never_invent_a_value`、`provenance_text_maps_to_the_three_channels_without_merging_them` | 分组后每个点都有归属（不丢尾桶）；分组键缺失时不编值；三种 provenance 通道不合并 |
| 分页与请求 | `cursor_paged_timelines_are_rejected_instead_of_silently_losing_the_order`、`the_request_pushes_carrier_type_asset_and_window_and_sorts_by_time_then_id`、`request::tests::time_window_must_be_self_consistent`、`time_window_expands_to_both_bounds` | 游标分页会破坏顺序 ⇒ 显式拒绝而非返回错序结果；排序键 `(time, id)` 确定 |
| 预算/取消/drain 钳制 | `a_deadline_hit_mid_drain_still_delivers_the_fetched_pages`、`a_record_budget_clamps_the_delivery_to_the_remaining_allowance`、`a_cancelled_token_stops_the_cross_source_query_and_is_reported_as_cancelled`、`record_budget_returns_partial_rows_and_never_skips`、`concurrent_drains_on_a_shared_budget_never_exceed_it` | **已取回的页不因超时被丢弃**（R-29 第三例的根治：结构不变式 `rows.len() == round_trips`）；预算钳制交付量、绝不跳读；取消是显式状态 |
| 可回溯 | `a_row_returned_by_a_query_walks_back_to_the_exact_bytes`（`import_e2e`）、`the_byte_range_locator_points_back_through_the_event_index_too`、`derived_rows_are_counted_as_untraceable_instead_of_claiming_success`、`locations_can_be_walked_back_from_the_asset_id` | 查询返回的行能走回确切字节；派生行被计为不可追溯而不是冒充成功 |
| 空结果≠成功 | `a_window_outside_a_dataset_span_names_the_dataset_instead_of_returning_empty`、`a_dataset_without_registered_sources_is_refused_not_read_as_the_whole_workspace`、`each_dataset_gets_only_its_own_events_in_the_shared_window`、`a_non_queryable_dataset_is_named_by_state` | 越界窗口点名数据集；无来源的数据集不得被读成整个工作区；共享窗口内数据集之间不串味 |

## 4. 测试数据版本

多 chunk 证据源由**两份真实录制的原始字节拼接**而成（非生成器），另有 GD-001 全量导入后的库、GD-S 场景数据集。数据集状态（READY / PARTIAL / 非可查询）在 `tests/fixtures/INDEX.csv` 与 `expected.yaml` 里有对应声明，`verify.sh --index` 170 条断言全绿。**Mock/合成数据的角色（`JPA-09-002` §16.3）**：`jpa_query` lib 的 41 项只证明窗口/边界/分组/排序这些查询语义本身（它们本来就该与数据来源无关）；**本包的验收依据是 `tests/timeline.rs` 6 项、`tests/limits.rs` 17 项、`tests/cross_source.rs` 16 项——它们跑在 GD-001 / GD-S 真实导入后的库与拼接后的两份真实录制上**，没有任何一项结论建立在造出来的事件序列上（造数据只能证明代码自洽，证明不了与真实 JFR 一致）。

## 5. 测试环境

Darwin 26.6.2 arm64；rustc 1.99.1；`cargo test --offline -p jpa-query --all-features`；真实 SQLite 工作区。`JPA-02-011` 的时钟语义只用本机单时钟源验证，**跨主机时钟偏移**未测（见 §7）。

## 6. 性能数据

同轮测试日志：`tests/timeline.rs` 6 用例 **43.78 s**、`tests/limits.rs` 17 用例 0.80 s、`tests/cross_source.rs` 16 用例 0.17 s。timeline 那 43.78 s 主要是多 chunk 证据的构造与导入，不是查询本身；据此**不能**给出查询延迟指标。真正的查询延迟量级参考来自 P2 存储门禁（`POC-07` §9.2：`A-sqlite/time-range` p50 36.64 ms 基线、单臂隔离复测 141.28 ms p95 ≤ 门槛 181.91 ms），且该数受宿主负载影响（R-34），本轮未重跑。

`JPA-08-006` 意义上的性能回归基准本轮**未建立**，已列入下一轮。

## 7. 已知限制

1. **时间线不含 Profile 采样流**：`Sample` 可作为点参与分组，但火焰图/时间轴联合视图属 UI WP（012~015，下一轮）。
2. **跨时钟关联只在单时钟源上验证**：`cross_source` 里 `a_cross_clock_overlap_without_a_mapping_produces_no_correlation_at_all`、`overlap_alone_yields_coincidence_and_can_never_be_recorded_as_causation` 钉的是「无映射就不关联」，真实多主机偏移映射（`JPA-02-011` §19）未实现。
3. **窗口边界 1 ms 容差是记账而非解决**：`window_edge_rounding` 只保证不静默，根因（epoch 与 ns 截断方向）在采集侧口径，需与 `JPA-03-003` 对齐后单独收紧。
4. 无查询延迟基线（§6），因此**不能声称时间线查询满足任何时延目标**。
5. **JDK 8 臂声明在本包不适用**（计划 §6 硬要求的逐包交代 ⇒ 清单 D-52）：时间线的数据源是 JFR 规范化后的事件与两份 **JDK 21 arm64** 真实录制的字节拼接，`ls tests/fixtures/jfr/` 实测无 `jdk8-*` 目录（JFR v0.9 按 D-48 显式 UNSUPPORTED），故本包没有 Rosetta x86_64 样本可声明；跨 JDK 版本的外推同样被 R-36 / R-38 拦住。

## 8. 验收结论

**ACCEPTED**（带 §7 限制）。判定关键在 §16.3 第 5/6/7 条：正常路径之外，越界窗口、无来源数据集、游标分页、预算耗尽、取消、drain 中途中断六类非正常路径各有专用断言，且「已取回的页必须交付」与「派生行计为不可追溯」两条直接对抗静默丢数据与静默造成功；可回溯性有从查询行走回原始字节的双向用例。§7 第 4 条是本包唯一未量化的面，按限制登记，不以功能正确性代替性能结论。
