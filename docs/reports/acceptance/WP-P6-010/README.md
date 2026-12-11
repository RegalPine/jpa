# WP-P6-010 Trace 树分析 —— 验收证据

依据 `JPA-09-002` §16.2；包名取该规范 §11 `JPA-WP-P6-010`（实现 Trace Tree、Span Tree 和 Span Link）。规范来源 `JPA-02-008` Trace 与 Span 本体、`JPA-01-008` 调用链分析、`JPA-04-009`。

## 1. 代码版本

Stage 5 commit `fba7cc1`（main）。实现位于 `crates/analysis-trace/src/tree.rs`（9 例）。plan §Stage 5 的硬约束：**孤儿 parent 不伪造虚拟根、缺失 Span 不补齐**，`TraceCompleteness` 显式分区，并沿用 `GD-P20` 的 `orphan_parent_span_count == 1`。

## 2. 构建结果

唯一 P6 门禁轮 `docs/reports/evidence/20261203T161148Z/`。本包直接目标：**`jpa_analysis_trace` lib 48 passed**（tree 9 例在内）+ `tests/golden_trace.rs` 13 例中的结构面三例 + CLI 黑盒 `gd_p25_trace_tree_reconciles_the_golden` + `jpa_parser_otel` 的 `gd_p20_*` 7 例（上游不破）。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 伪造闸门 | `the_two_fabrication_gates_are_const_false` | 「造虚拟根」与「补父 Span」两条路径是**常量 false**——不是靠条件绕开，而是没有代码路径 |
| 悬挂不充根 | `a_dangling_parent_is_never_counted_as_a_root` | parent 指向不存在的 Span 时，该 Span 既不算根也不被丢弃 |
| 完整才声明完整 | `a_complete_batch_claims_complete_and_carries_no_orphans` | 只有真完整批次才声明 COMPLETE，且此时孤儿数必为 0 |
| 不补齐 | `a_missing_parent_declared_by_the_source_is_not_repaired` | 源里声明了 parent 但 Span 缺失时**不修复**，原样报缺口 |
| 链止于缺口 | `chains_stop_at_the_gap_instead_of_inventing_a_root` | 追溯链条停在缺口处，不向上虚构一个根 |
| 自环不死循环 | `a_self_parent_does_not_loop_forever` | parent 指向自身的脏数据不会让遍历转圈 |
| 无身份不猜 | `a_span_without_identity_is_counted_not_guessed` | 缺 trace_id/span_id 的 Span 只计数，不参与树形推断 |
| 子表口径 | `children_are_listed_only_for_attached_edges` | children 列表只含真正挂上的边（与 `attached_edges` 同口径） |
| 跨 trace 父子 | `cross_trace_parentage_resolves_by_the_parent_trace_key` | 跨 trace 的父子按 parent trace key 解析，不静默并树 |
| golden 对账 | `golden_trace.rs::structure_face_matches_the_golden_counts` / `orphan_parent_pairs_are_itemised_verbatim` / `c5_missing_parents_are_neither_filled_nor_roots` | `GD-P25` 实测 **90 根 / 84 挂载边 / 6 悬空父 / 0 补父 / 0 合成根**，且悬空 parent 对**逐条列出**（不只是计数） |
| id 风格 | `golden_trace.rs::gd_p25_ids_are_base64_not_hex` | `id_style_counts = [["base64", 180]]`——与 hex 夹具分立（Stage 5 hex-first 修正） |

## 4. 测试数据版本

`tests/golden/trace/GD-P25-jdk21-otlp-json-spans.yaml`（结构面计数 + 悬空对清单）+ `tests/golden/trace/GD-P27-negative-and-GD-P20-synthetic.yaml`（负样本面）+ `GD-P20` 原夹具（`orphan_parent_span_count == 1` 未破）。

## 5. 测试环境

Darwin 26.7.3 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`；`jpa trace tree --file <otlp.json> [--thread-dump <dump>]` 黑盒走同一条 service 通道。

## 6. 性能数据

建树是 O(Span 数) 两次遍历（索引 + 挂载）；无 10⁵ Span 实测曲线（同 D-90 族）。`spans_without_identity` 与 `dangling_parent_count` 随输出披露，便于识别异常规模。

## 7. 已知限制

1. `tree.completeness` 的序列化是 `Partial`（`analysis-trace` 的 Display 口径），而 `graph.graph_completeness` 是 `"PARTIAL"` 字符串——**两者口径不同不可互换断言**，已在 CLI 用例注释写明。
2. Span Link（`links` 字段）本轮只做计数与逐条保留，不参与树形与关键路径。
3. 多 trace 合并视图（跨 trace 的同名服务聚合）未实现，属可视化轮。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。「不伪造」是本包的实质判据，已用常量 false 闸门 + 逐条悬空清单 + golden 五数（90/84/6/0/0）三重钉住；满足 §16.3 第 5/6/7 条。零新增外部依赖。
