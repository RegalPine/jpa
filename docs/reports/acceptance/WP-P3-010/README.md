# WP-P3-010 线程关系模型 —— 验收证据（P6 补账）

依据 `JPA-09-002` §16.2；包名取该规范 §8 `JPA-WP-P3-010`（建立线程等待关系和锁拥有关系）。**本包是 P3 遗留项，按 plan 裁定 O2 并入 P6 Stage 2/4 交付**，故台账行为「P3 包 / P6 完成」的补账（⇒ P6 清单 §5 偏差族）。

## 1. 代码版本

Stage 2 commit `69b89b6`（domain + 存储表）+ Stage 4 commit `7936afb`（等待图构建）。实现分布：

- `crates/domain/src/lock.rs`：`WaitGraphNodeKind` / `WaitGraphNode` / `WaitEdge` / `WaitForGraph`（含 `is_dangling()` 语义）；
- `crates/analysis-thread/src/wait_graph.rs`：`GraphInput` / `EdgeProvenance`（`is_aqs_side()`）/ `BuiltGraph` / `build()`；
- `crates/data-access/src/entity_store/lock.rs`：`LockEvent::TABLE = "lock_event"`、`ThreadLifecycleEvent::TABLE = "thread_lifecycle_event"`。

## 2. 构建结果

唯一 P6 门禁轮 `docs/reports/evidence/20261203T161148Z/`。本包直接目标：`jpa_domain` lib 266 passed + `tests/enum_cardinality.rs` 26 例 + `tests/serde_contract.rs` 19 例（等待关系枚举在内）；`jpa_data_access` `entity_store.rs` 23 例（`wp_p6_004_lock_event_roundtrip_keeps_absent_null`、`wp_p6_001_thread_lifecycle_event_roundtrip_keeps_carrier_null`）+ `entity_store/lock.rs` 内联 `table_names_are_the_three_declared_by_the_spec`；`jpa_analysis_thread` lib 37 passed 内 wait_graph 段。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 枚举基数 | `jpa_domain` `tests/enum_cardinality.rs`（26 例集合内） | `WaitGraphNodeKind` / `LockEventKind` 等基数逐个钉死，加值必红 |
| serde 契约 | `tests/serde_contract.rs`（19 例集合内） | 往返保真 + `schema_version` 不漂移 |
| 空值语义 | `wp_p6_004_lock_event_roundtrip_keeps_absent_null` | 缺失字段往返后仍是 NULL，**不被默认值填成 0/空串** |
| 载体空值 | `wp_p6_001_thread_lifecycle_event_roundtrip_keeps_carrier_null` | Carrier 引用缺失保持 null，不退化成「0 号线程」 |
| 表名对账 | `table_names_are_the_three_declared_by_the_spec` / `promoted_columns_match_the_spec_table_names` | 存储表名与提升列必须与规范声明一致（防止实现自造表名） |
| 投影一致 | `jpa_analysis_lock` `graph.rs::same_graph_is_projected` / `every_edge_lands_in_exactly_one_view` | 等待关系与锁拥有关系**同一张图**，边不重复计数 |

## 4. 测试数据版本

`tests/golden/thread/GD-S07-deadlock-wait-graph.yaml`（counts 段：31 线程 / 4 / 2 / 3 / 7 / 2 / 2 / 4 / 2 / 4）；`tests/fixtures/threaddump/GD-S07-*` 双臂 + `-l` 变体；`INDEX.csv` 60 行。

## 5. 测试环境

Darwin 26.7.3 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`；SQLite A 臂建表（`CREATE TABLE IF NOT EXISTS` 的同名 no-op 陷阱已在 storage 侧注释与自检处理）。

## 6. 性能数据

图构建 O(线程 + 锁事件)，`BuiltGraph` 带预算声明；无 10⁴ 线程实测曲线（同 D-90 族）。

## 7. 已知限制

1. **P3 期间的原始交付面只有 parser 层**：关系模型在 P3 未建，故本包实际完成时间是 P6——台账 `Actual Finish` 记 P6 日期并在 Acceptance 里写明补账性质（⇒ P6 清单 §5）。
2. `EdgeProvenance` 记录边的来源（monitor / AQS 两侧），但**同一条关系的跨快照演化**未建模。
3. B 臂（列式）对这三张表无回读通道（沿用 P5 D-87 口径）。

## 8. 验收结论

**ACCEPTED（P6 补账，带 §7 限制）**。关系模型的两侧（等待 / 拥有）在 domain 有实体与基数守卫、在存储有表名与空值往返用例、在分析层有同图投影断言；满足 §16.3 第 5/7 条。零新增外部依赖。
