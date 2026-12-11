# WP-P6-008 逻辑调用关系分析 —— 验收证据

依据 `JPA-09-002` §16.2；包名取该规范 §11 `JPA-WP-P6-008`（建立同步调用、异步提交、异步执行和回调之间的关系）。规范来源 `JPA-01-008` 调用链分析业务规范、`JPA-04-009`、`JPA-02-008`。

## 1. 代码版本

Stage 5 commit `fba7cc1`（main）；`domain` 侧 `LogicalCallRelation` 在 Stage 2 commit `69b89b6`。实现位于 `crates/analysis-trace/src/logical_call.rs`（6 例）。四类关系（同步调用 / 异步提交 / 异步执行 / 回调）**穷尽且无第五桶**，每条关系自带关联方法、置信度与两端端点。

## 2. 构建结果

唯一 P6 门禁轮 `docs/reports/evidence/20261203T161148Z/`。本包直接目标：**`jpa_analysis_trace` lib 48 passed**（logical_call 6 例 + critical_path 的成对护栏 9 例）+ `tests/golden_trace.rs` 13 例（`c2_overlap_is_counted_but_never_becomes_an_edge`）+ CLI 黑盒 `gd_p25_critical_path_never_turns_overlap_into_an_edge`。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 四类穷尽 | `the_four_kinds_are_distinguished_without_a_fifth_bucket` | 关系类型只有四类，任何其他判定落不到第五桶（枚举基数另有 `jpa_domain` 守卫） |
| 重叠无路径 | `overlap_has_no_construction_path_at_all` | **时间重叠根本不存在构造关系的代码路径**——这是机械可检的结构性禁令，不是运行期检查 |
| 逐条带依据 | `every_relation_carries_method_confidence_and_endpoints` | 每条关系必带 method / confidence / 两端端点，缺一不进结果集 |
| 跨 trace 拒绝 | `a_cross_trace_parent_is_rejected_rather_than_downgraded` | 跨 trace 的 parent 直接拒绝，不降级成一条弱关系（降级等于默许错挂） |
| 空批仍普查 | `a_root_only_batch_yields_no_relations_but_still_counts_kinds` | 只有根 Span 的批次无关系，但四类计数照常输出（0 是普查结果不是缺字段） |
| 线程歧义 | `an_unidentified_thread_pair_is_not_read_as_a_thread_change` | 身份未定的线程对不被读成「发生了线程切换」 |
| 重叠≠调用 | `golden_trace.rs::c2_overlap_is_counted_but_never_becomes_an_edge` | `GD-P25` 带 focus 实测 **overlap 242 / cross 242 / same 0 / edges_from_overlap 0**——242 组重叠产出 0 条边 |
| 禁词非空转 | `critical_path.rs::the_banned_phrase_check_is_not_vacuous` | 内联禁词断言本身有命中面（防「扫了个空字符串」式假绿） |

## 4. 测试数据版本

`tests/golden/trace/GD-P25-jdk21-otlp-json-spans.yaml`（C2 段四项计数）+ `tests/fixtures/trace/` 五件 OTLP 夹具（GD-P25/P26/P27/P28/P29）+ `GD-P20` 四负样本（未破）。

## 5. 测试环境

Darwin 26.7.3 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`；`critical_path` 的 overlap 枚举需 `--focus housekeeping`（无 focus 时**完全不枚举**，见 §7）。

## 6. 性能数据

重叠对枚举是 O(n²) 且有显式 pair 预算：`an_unset_budget_refuses_the_traversal`、`an_exhausted_pair_budget_degrades_to_a_declared_partial_result`。`GD-P25` 带 focus 实测 `examined = 5499` 对、`overlap = 242`；更大规模无实测曲线（同 D-90 族）。

## 7. 已知限制

1. **无 focus 时 overlap 恒为 0**：`CriticalPathInput.focus = None` 时不枚举重叠对，因此 `overlap_pairs == 0` 是**未枚举**而不是「没有重叠」。用例注释已写明，报告侧同样披露（`overlap_never_became_a_call()` 的定义要求 `overlap_pairs > 0`，无 focus 时该断言恒 false，故移到 focus 路径）。
2. 「已观测 vs 推断」的分区在 `critical_path` 与 `jvm_link` 侧承担，本包只出关系与依据，不做分区聚合。
3. 无 OTel SDK 上下文传播的真实样本，回调类关系的来源只有 POC-12 自产件。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。「重叠≠调用」按 plan §Stage 5 要求做成了**内联禁词 + 用例黑盒双侧**的机械可检断言，且反证用例（禁词非空转、空批仍普查）挡住了假绿路径；满足 §16.3 第 5/6/7 条。零新增外部依赖。
