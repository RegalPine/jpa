# WP-P6-005 锁竞争分析 —— 验收证据

依据 `JPA-09-002` §16.2；包名取该规范 §11 `JPA-WP-P6-005`（实现等待时间、持有时间和竞争热点分析）。规范来源 `JPA-04-007`（GAP-1 定稿稿）§9.1 等待时间口径表、`JPA-01-006`、`JPA-02-011` 时间与关联语义。

## 1. 代码版本

Stage 4 commit `7936afb`（main）。实现位于 `crates/analysis-lock/src/contention.rs`（12 例）。四口径 `WaitTimeCaliber`（Actual / SnapshotIntervalInferred / SampledEstimate / VmReported / Unknown）**永不合并成一个数**；持有时间只给界不给测量值。

## 2. 构建结果

唯一 P6 门禁轮 `docs/reports/evidence/20261203T161148Z/`。本包直接目标：**`jpa_analysis_lock` lib 32 passed**（contention 12 例在内）+ `jpa_application` lib 93 passed 内的 `lock_service` 用例 + CLI 黑盒 `crates/app-cli/tests/thread_lock_trace.rs` 13 例（`a_second_snapshot_is_the_only_way_to_repeat_an_observation` 等）。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 单快照无聚合 | `a_single_snapshot_yields_no_aggregatable_record` | 单次 dump 没有任何可聚合的竞争记录（`aggregatable = 0`） |
| 下界生成 | `two_snapshots_turn_a_wait_into_a_lower_bound` | 只有重复观测才把等待变成「≥ 快照间隔」的下界 |
| JFR 口径 | `a_jfr_duration_is_a_lower_bound_not_an_exact_wait` | JFR 自报等待时长是下界，不参与精确措辞 |
| 口径不合并 | `the_four_calibers_never_sum_into_one_number` | 四口径分别出数，**不存在跨口径合计**这一列 |
| 单口径发布 | `a_single_caliber_does_publish_a_total` | 同口径内可以给合计（`publishable_total_ns`），且标注全为下界 |
| 持有者未知 | `an_unknown_owner_stays_unknown` | 找不到持有者时保持 unknown，绝不从「唯一活跃线程」反猜 |
| 持有者选取 | `a_holder_on_the_same_lock_is_used_and_self_lock_is_skipped` | 同锁持有者可用作下界，但自等（self-wait）跳过 |
| 证据兜底 | `a_record_without_a_locator_still_carries_its_event_id` / `an_empty_locator_is_refused_and_the_record_is_dropped` | 空 locator 拒绝入库；缺 locator 的记录退回 event_id 而非丢弃溯源 |
| 持有时间 | `hold_time_is_bounded_not_measured` | 持有时间只有界，绝不写成实测值 |
| 热点排序 | `hotspots_rank_by_observed_count_not_by_an_averaged_duration` | 热点按观测次数排序——对下界取平均是伪造精度 |
| 冲突撤销 | `mixing_calibers_on_one_lock_withdraws_the_duration` | 同一锁上出现混口径时撤销时长，只留计数 |
| 跨快照重复计数披露 | 应用层 `LockContentionSummary::distinct_relations_in_stats` + notes（`lock_service.rs`） | `GD-S07` 双臂实测 16 条记录 / **8 个不同等待关系** / 208 s：合计是逐条下界之和而非去重总时长，倍数必须在报告里可见（⇒ P6 清单 §5 偏差） |

## 4. 测试数据版本

`tests/fixtures/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/{thread-dump.txt,thread-dump-2.txt}`（时间行 `2026-12-01 10:45:13` / `10:45:26`，相差 **13 s**，是观测量不是构造值）；`INDEX.csv` 入账条目与 sha256 可复算。

## 5. 测试环境

Darwin 26.7.3 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`；`timeline_naive_ns` 解析 dump 自带时间行（无外部依赖，O3）。

## 6. 性能数据

重复观测按相邻快照的 (线程, 锁) 集合求交，复杂度 O(快照数 × 等待事件数)；未做 10³ 快照序列的实测时延曲线（同 D-90 族）。

## 7. 已知限制

1. **合计口径的重复计数**：`SNAPSHOT_INTERVAL_INFERRED` 的下界按**等待事件**逐条赋间隔，同一关系在 k 份快照出现即贡献 k × 间隔。本轮处置是**披露而非重算**（应用层加 `distinct_relations_in_stats` + notes 写明倍数），因为另算一个「去重总时长」会在 `totals_by_caliber` 之外造出第二真相。已登记偏差并进入风险表。
2. 分辨率等于快照间隔本身——间隔大于真实等待时间时，短等待全部不可见（这是采样语义，不是缺陷）。
3. 无 JFR 真实锁事件夹具参与 CLI 侧对账，混口径路径只在库内用例覆盖。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。四类口径不合并、单快照不可聚合、热点不用均值、持有时间只给界，均有显式断言；本轮实测暴露的重复计数**已如实披露并登记**，未用汇总掩盖。满足 §16.3 第 5/6/7 条。零新增外部依赖。
