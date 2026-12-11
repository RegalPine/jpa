# WP-P3-007 GC 事件规范化 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §8 `JPA-WP-P3-007`（统一 GC 周期、Pause、Heap 和 Collector 信息）为准，本轮展开为可验收清单：四类信息归一化到领域模型、指标口径与 `expected.yaml` 对账、单位与未知值语义。本文的「归一化」与官方包名的「规范化」同义（代码层 crate/test 名为 `gc_log_normalization`，不再改名以免双口径）。规范来源 `JPA-01-005`、`JPA-02-005`、`JPA-02-012`。

## 1. 代码版本

Git `25ce913` + Stage B 未提交工作区改动。workspace `0.5.0`。实现位于 `crates/data-access/src/entity_store/gc_log.rs`（归一化落位 + 桶划分），上游是 `crates/parser-gc-log`（WP-P3-006），下游进 `entity_store.rs` 的统一模型。

## 2. 构建结果

唯一 Stage B 门禁轮 `docs/reports/evidence/20261201T095850Z/` 全 PASS。本包直接目标：**`tests/gc_log_normalization.rs` 14 passed**、`jpa_data_access` lib 19、`tests/entity_store.rs` 14；全库定稿 1 403 passed / 74 目标 / 3 ignored / 0 failed。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 落位与桶划分 | `every_record_type_has_a_domain_slot`、`every_record_lands_in_exactly_one_bucket`、`planned_gc_category_list_covers_the_four_named_items`、`normalization_is_idempotent_and_traceable` | 周期/停顿/堆/收集器四类各有领域归属且**恰好落一个桶**（多算与漏算都会红）；归一化幂等且保留溯源 |
| 与期望对账 | `normalized_numbers_satisfy_the_expected_yaml_bounds`、`gc_cycles_normalize_to_the_baseline_counts`、`cycle_counts_agree_with_a_direct_text_scan`、`collector_is_normalized_on_cycles_and_metadata`、`heap_usage_normalizes_to_bytes_with_collector_semantics`、`pauses_split_into_cycle_and_phase_sources` | 归一化后的数字**落进 `expected.yaml` 声明的区间**；周期数与「直接文本扫描」这一**独立算法**得到的计数一致（不是自我循环验证）；停顿按周期源与阶段源分列，避免同一停顿被计两次 |
| 未知值语义 | `unit_unknown_usage_never_becomes_zero_bytes`、`unrecognized_action_words_stay_unknown`、`unparsed_lines_are_not_normalized_twice`、`payload_contract_mismatch_becomes_a_quality_row` | 单位未知的堆使用**绝不折算成 0 字节**（0 与未知是两个事实）；未识别动词语义保持 unknown；未解析行不参与归一化（避免二次计数）；契约不符降级为质量记录 |

## 4. 测试数据版本

输入是 WP-P3-006 的六份 GD-V 真实矩阵 + GD-002 + GD-S03/S04/S06/S07；期望值来源 `tests/fixtures/*/expected.yaml`（含 `analysis_must` 的场景）与 `INDEX.csv` 的 `expected_summary` 列，`tests/fixtures/scripts/verify.sh --index` 170 条断言全绿。B-2 期间修正过一处口径：负载侧 pool 峰值的统计定义在 `tests/fixtures/README.md` 与相关 `expected.yaml` 里同步更新（否则同一数字在两处不同源）。

**Mock/合成数据的角色（`JPA-09-002` §16.3）**：`crates/data-access/tests/gc_log_normalization.rs` 的 **14 项 `#[test]`** 不是拿自造日志行去验自造的归一化结果——样本一律由 `scenario_log()`（`:106-110`，拼 `tests/fixtures/gclog/{dir}/raw/gc.log` 并 `assert!(path.exists())`）从磁盘读真实文本，已知答案从同目录 `expected.yaml` 的 `lower_bound` 段读（`:359-362`）并在 `normalized_numbers_satisfy_the_expected_yaml_bounds`（`:582`）**对账到数字**；第二条独立证据链 `cycle_counts_agree_with_a_direct_text_scan`（`:468`）走 `text_cycles()`（`:306`，自己 `read_to_string` 后按 `gc,start` 语义重数），**不复用解析器输出**，因此不是自我循环验证。lib 层的内联日志行只用于单元语义（动词识别、单位换算分支），不得也不曾被拿去充当「GC 归一化正确」的结论证据。

## 5. 测试环境

Darwin 26.6.2 arm64；rustc 1.99.1；`cargo test --offline -p jpa-data-access --all-features`，真实 SQLite 落库。GC 指标中的「吞吐/停顿占比」依赖完整周期序列，本机样本均为**秒级短录制**，不构成长时间运行结论。

## 6. 性能数据

同轮测试日志：`tests/gc_log_normalization.rs` 14 用例合计 **14.25 s**（含对 GD-V2/V5 全量归一化与逐数字对账）。按体积粗算，归一化+对账链路在 1.4 MB（GD-V5，12,459 行）量级上是秒级；**这是测试总耗时的粗估，不是解析吞吐基准**，因此本包不给 GC 指标的 p95/p99 计算开销结论（属 `JPA-08-004`/`JPA-08-005`）。

## 7. 已知限制

1. **GC 指标只做归一化，不做分析结论**：promotion failed / to-space exhausted / 分配速率退化等判定属 `JPA-04-006` GC 分析引擎（下一轮），本包不得被读成「GC 分析已可用」。
2. **堆使用归一化保留 collector 语义但不做跨周期趋势**：分代（young/old 分区）与非分代 ZGC 的堆语义差异用不同 label 表达，趋势聚合未实现。
3. **`unparsed` 行不参与归一化** ⇒ 归一化后的 GC 次数在 JDK 8 Legacy G1 上会低于日志里的行数，这是设计结果；差异量已被 `cycle_counts_agree_with_a_direct_text_scan` 显式量化。
4. 无长时间运行样本（≥1 h），GC 频率类指标（次/分钟）在本轮数据上没有意义。
5. **JDK 8 臂经 Rosetta x86_64 运行，不代表真实 x86 硬件行为**（计划 §6 的硬要求，⇒ **R-38 / D-52**）：输入的 GD-V1 / GD-V2 目录名即 `jdk8-darwin-x86_64`，其 Legacy GC Log 的时间戳精度、GC 线程命名与停顿口径均受转译层影响——本包的 JDK 8 侧结论只在「能解析并落进 `expected.yaml` 声明区间」这个强度上成立，不得被读成 x86 部署环境的性能基线。

## 8. 验收结论

**ACCEPTED**（带 §7 限制）。判定关键在 §16.3 第 5/6/7 条：归一化的正确性由两条独立证据链支撑——`expected.yaml` 声明区间 + 与直接文本扫描的计数一致，而不是只与解析器自己的输出对比；「未知单位不等于 0」「未解析行不二次归一化」「每记录恰落一桶」三条是对抗静默造数与静默双计数的直接断言。§7 第 1 条是包间边界，已在追溯矩阵中把 GC 分析类需求指向下一轮 WP。
