# WP-P6-012 Trace 与 JVM 关联 —— 验收证据

依据 `JPA-09-002` §16.2；包名取该规范 §11 `JPA-WP-P6-012`（实现 Span 与线程、方法、Profile 和 JVM 事件的证据关联）。规范来源 `JPA-04-009` Trace 关联分析规范（P6 Stage 0.1 定稿）、`JPA-02-011` 时间与关联语义、`JPA-01-011` 性能根因分析。

## 1. 代码版本

Stage 5 commit `fba7cc1`（main）；`domain` 侧 `CorrelationEvidence` 在 Stage 2 commit `69b89b6`。实现位于 `crates/analysis-trace/src/jvm_link.rs`（15 例）。plan §Stage 5 硬约束：**已观测关联与推断关联分区输出**，各自带依据与置信度；无法关联者保持 `unlinked`（`GD-P20` 的 ghost-thread 负样本）。**置信度类型唯一定义地是 `kernel::{Confidence, ConfidenceLevel}`（唯一定义地 `crates/kernel/src/confidence.rs`）、三元组载体是 `domain::relation::CorrelationMetadata`（三元组载体，`crates/domain/src/relation.rs:359`），本包不得另建一套也不得依赖 `query`（计划字面写「复用 `query::correlation`」，照字面做即跨层违规 ⇒ P6 清单 D-102）**（⇒ 架构守护 + `domain` 内 grep 断言双防线）。

## 2. 构建结果

唯一 P6 门禁轮 `docs/reports/evidence/20261203T161148Z/`。本包直接目标：**`jpa_analysis_trace` lib 48 passed**（jvm_link 15 例在内）+ `tests/golden_trace.rs` 13 例中的 C1/方法维/快照面五例 + CLI 黑盒 `the_link_arm_declares_which_evidence_was_supplied`（`jpa trace link`，本轮唯一退 0 的命令）。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 四分区 | `the_four_partitions_are_kept_apart` | 已观测 / 推断 / 未验证 / 未关联四桶**互不合并**，求和不重复计数 |
| 名字≠不存在 | `an_uncovered_name_is_not_read_as_thread_nonexistence` | dump 没覆盖到的线程名不等于该线程不存在（缺席 ≠ 零） |
| 冲突不入桶 | `an_identity_conflict_enters_no_partition` | 身份冲突的行哪一桶都不进，单独报冲突 |
| 空名分立 | `an_empty_name_is_not_merged_with_an_uncovered_one` | 空名与未覆盖名不合并（两种缺口成因不同） |
| 复用上界 | `a_tid_reverse_lookup_stops_at_the_reuse_ceiling` | 按 tid 反查止于复用置信上界，超出即停（Stage 5 定论：golden 键 `tid_inferred_spans` 对应 `thread.inferred` 桶，标签常量 `LABEL_THREAD_ID_INFERRED`） |
| 跨线程禁借 | `a_lock_event_on_another_thread_is_blocked_not_borrowed` | 别的线程上的锁事件不能被借来当本 Span 的证据 |
| 单证降级 | `a_single_lock_evidence_is_downgraded_and_disputed` | 只有一条证据时降级并标 disputed，不升格为已观测 |
| 三证升格 | `three_independent_proofs_raise_a_multi_evidence_row` | 三条独立证据才允许进多证据档（升格有门槛） |
| GC 是共现 | `gc_coincidence_is_reported_as_coincidence` | GC 与 Span 同窗只报共现，绝不写因果 |
| 因果禁令非空转 | `the_causal_ban_is_not_vacuous` | 因果禁词断言有命中面（防空跑假绿） |
| 复用无生命周期 | `a_reused_thread_id_without_lifecycle_cannot_borrow_an_identity` | 复用 tid 且无生命周期证据时不得借用身份 |
| 预算两路 | `an_unset_budget_refuses_the_linking` / `an_exhausted_pair_budget_degrades_to_a_declared_partial_result` | 未设预算拒绝、耗尽显式降级 |
| 逐行依据 | `every_row_states_its_method_basis_and_confidence` | 每一行都带方法、依据、置信度三项 |
| 规范键名 | `the_official_semantic_convention_keys_are_accepted_too` | 按 `JPA-02-011` 语义约定键名也能取到证据（键名不锁死） |
| golden 对账 | `golden_trace.rs::c1_partitions_match_the_golden_buckets` / `c1_inferred_rows_are_exactly_the_golden_six` / `the_unverified_split_keeps_91_and_59_apart` / `method_dimension_and_instrument_events_match_the_golden` / `jstack_snapshot_face_matches_the_golden` | `GD-P25 × GD-S07` 实测 `rows 349`；Thread 臂 150 已观测 + 6 未关联、Method 臂 174 + 6、Lock 臂 19 条推断、Profile / GC 两臂 **0（未供）** |
| unlinked 保持 | `golden_trace.rs::gd_p20_ghost_thread_stays_unlinked` | ghost-thread 负样本仍留在 unlinked，不被任何桶吸走 |
| 未供不冒充 | CLI `the_link_arm_declares_which_evidence_was_supplied` | `arms_that_were_supplied` 显式列出供了哪几臂；未供臂的 0 是否定不了结论的 0 |

## 4. 测试数据版本

`tests/golden/trace/GD-P25-jdk21-otlp-json-spans.yaml`（C1 分区 + 方法维）+ `tests/golden/thread/GD-S07-deadlock-wait-graph.yaml`（锁事件侧）+ `GD-P20` ghost-thread 夹具。

## 5. 测试环境

Darwin 26.7.3 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`；`jpa trace link --file <otlp.json> --thread-dump <dump>` 为双臂实跑通道。

## 6. 性能数据

五维关联按 Span × 证据行两级索引，pair 预算有闸门；`rows = 349`（180 Span × 双臂）为实测规模点，10⁴ Span 无曲线（同 D-90 族）。

## 7. 已知限制

1. **Profile 与 GC 两臂本轮传空切片**：没有 JFR 读取器接入该通道，其 0 **不是**「没有相关性」的结论，已在 `arms_that_were_supplied` 里声明（⇒ P6 清单 §4.2）。
2. 交叉验证依赖 **JFR 锁事件 × Span 时间窗 × `jstack -l` ownable synchronizers** 三方对齐，本轮只有后两方有真实夹具，JFR 锁事件面缺样本。
3. `GD-P25` 是 POC-12 自产 OTLP，非真实 OTel SDK 数据（⇒ plan §风险表第 2 行），关联策略可信度因此限定在该夹具上。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。四桶分立、升格有门槛、单证必降、未供臂显式声明、负样本保持 unlinked——五条主判据各有库内 + golden + CLI 三层断言；满足 §16.3 第 5/6/7/8 条。零新增外部依赖。
