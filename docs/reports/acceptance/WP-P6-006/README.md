# WP-P6-006 锁依赖图 —— 验收证据

依据 `JPA-09-002` §16.2；包名取该规范 §11 `JPA-WP-P6-006`（实现线程等待关系和锁拥有关系分析）。规范来源 `JPA-04-007`（GAP-1 定稿稿）依赖图章节、`JPA-02-004` 引用语义、`JPA-02-006`。

## 1. 代码版本

Stage 4 commit `7936afb`（main）；等待关系实体在 Stage 2 commit `69b89b6`。实现位于 `crates/analysis-lock/src/graph.rs`（9 例，投影视图层）+ `crates/analysis-thread/src/wait_graph.rs`（等待图构建，同一份 `DumpBundle` 只建一张图）。**关键事实：`WaitForGraph.edges` 含悬挂边**——悬挂与实边在同一集合里，必须用 `is_dangling()` 单独计数。

## 2. 构建结果

唯一 P6 门禁轮 `docs/reports/evidence/20261203T161148Z/`。本包直接目标：**`jpa_analysis_lock` lib 32 passed**（graph 9 例在内）+ `jpa_analysis_thread` lib 37 passed 内 wait_graph 段 + `tests/deadlock.rs` 14 例（图降级断言在内）+ CLI `jpa lock graph` 黑盒 `gd_s07_lock_projection_keeps_the_edge_caliber`。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 同源投影 | `same_graph_is_projected` | 锁视图与线程视图从**同一张图**投影，不存在两份图 |
| 边不重复 | `every_edge_lands_in_exactly_one_view` | 每条边只落一个视图，跨视图求和不会翻倍 |
| 悬挂可见 | `a_dangling_edge_stays_visible_as_an_unowned_lock` | 持有者未知的边保留在图里并标为无主锁，**不被静默删除** |
| 多持有者 | `multiple_holders_on_one_lock_are_all_kept` | 一锁多持有者全部保留，不挑一个 |
| 自等标记 | `a_holder_that_is_also_waiting_is_flagged_not_removed` | 既持有又等待的线程打标保留（这是死锁前兆，删掉等于抹证据） |
| 声明无边 | `declared_locks_without_edges_are_reported_separately` | 被声明但没有任何边的锁单独报告，不与 0 边混淆 |
| 空图预算 | `an_empty_graph_projects_to_nothing_and_keeps_the_budget_check` | 空图也要过预算检查，不被短路绕过 |
| 预算显式 | `an_unset_budget_is_reported_instead_of_running_unbounded` | 未设预算时报「未设」而不是无界跑 |
| 无证据不成环 | `edges_without_evidence_are_not_cycle_admissible` | 缺证据的边不参与环判定（§16.3 第 7 条：可追溯才可下结论） |
| 口径钉住 | `app-cli` `gd_s07_lock_projection_keeps_the_edge_caliber` | `GD-S07` 实测 **8 条边 = 4 实边 + 4 悬挂**，产品侧另出 `resolved_edge_count = 4` 与 golden 的 `wait_for_edge_count: 4` 对齐；渲染层不做减法、不改 golden |

## 4. 测试数据版本

`tests/golden/thread/GD-S07-deadlock-wait-graph.yaml`（counts 逐项 31/4/2/3/7/2/2/4/2/4 + cycles 逐跳带 `wait_line` / `owner_hold_line` + variants 行号 −1 规则 + constraints）；夹具 `GD-S07` 双臂 + `-l` 变体。

## 5. 测试环境

Darwin 26.7.3 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`；golden 复算入口 `bash tests/fixtures/scripts/verify.sh`（Stage 0.5 已接 DS-TRACE 分支）。

## 6. 性能数据

投影是边的单遍分组；无 10⁴+ 边规模的实测曲线（同 D-90 族）。预算超限路径有断言（`an_unset_budget_is_reported_instead_of_running_unbounded`）。

## 7. 已知限制

1. 悬挂边比例高时（`GD-S07` 为 4/8）图的可用语义显著下降，本包只报可见性，**不**推断无主锁的真实持有者。
2. 跨快照的图演化（边何时出现/消失）未实现——本轮只给单张图的投影与统计。
3. `GD-S07` 双 snapshot 的图是后一份的瞬时图，边级时间维未建模。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。悬挂边可见性、边不重复计数、无证据边不参与成环三条是本包实质风险面，各有库内 + CLI 双侧断言且与 golden 逐数一致；满足 §16.3 第 5/6/7 条。零新增外部依赖。
