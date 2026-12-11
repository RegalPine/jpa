# WP-P6-003 线程池分析 —— 验收证据

依据 `JPA-09-002` §16.2；包名取该规范 §11 `JPA-WP-P6-003`（实现线程池容量、任务排队、活跃线程和饱和度分析）。规范来源 `JPA-02-006`、`JPA-04-007`、`JPA-01-006`；饱和度与饥饿的语义边界取 `JPA-04-007` GAP-1 重写定稿稿。

## 1. 代码版本

Stage 4 commit `7936afb`（main），workspace `0.5.0`。实现位于 `crates/analysis-thread/src/pool.rs`（16 例）+ `domain/src/thread.rs` 的 `ThreadPool` / `ThreadPoolSnapshot`（Stage 2 commit `69b89b6`，EntityMapping 在 `crates/data-access/src/entity_store/`）。**核心纪律：计数缺失是 indeterminate，不是零。**

## 2. 构建结果

唯一 P6 门禁轮 `docs/reports/evidence/20261203T161148Z/`。本包直接目标：**`jpa_analysis_thread` lib 37 passed**（pool 16 例在内）+ `tests/guardrails.rs` 12 例中的 3 例 + `jpa_domain` lib 266 passed 内的 `ThreadPool*` 基数与 serde 往返 + `jpa_data_access` 往返用例 + CLI `jpa thread pool` 黑盒。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 容量判定 | `a_growth_of_queue_at_maximum_is_a_capacity_shortfall` | 队列增长**且**活跃数顶到 maximum 才判容量不足（两个条件缺一不可） |
| 无界队列 | `an_unbounded_backlog_is_never_reported_as_rejection_risk` | 无界队列的积压绝不报成「拒绝风险」——两者语义不同 |
| 缺值三态 | `an_absent_counter_is_indeterminate_not_zero` / `an_absent_active_count_leaves_the_pool_cause_insufficient` | 计数器缺失 → indeterminate，绝不落到 0 也不落到「正常」 |
| 不猜阈值 | `saturation_without_any_threshold_guessing_stays_an_observation` | 没有声明式阈值时饱和度只是观测值，不升格为结论 |
| 歧义披露 | `two_shapes_at_once_are_reported_as_ambiguous_not_picked` | 同时命中两种形态时报 ambiguous，不挑一个输出 |
| 计数器回退 | `counters_that_move_backwards_are_a_reset_not_a_negative` | 计数倒退判 reset（进程重启），不产出负数时长 |
| 序列纯净 | `mixed_pool_series_is_refused` | 混池序列（不同池混在一起）直接拒绝出数 |
| 时序纪律 | `reversed_timestamps_are_reported_not_silently_sorted` | 时间戳倒序原样上报，不静默排序掩盖数据问题 |
| 趋势禁令 | `a_single_snapshot_gives_no_trend` + `guardrails::a_single_pool_snapshot_produces_no_trend` | 单快照绝不出趋势（库内 + CLI 黑盒双侧钉住） |
| 缺读数 | `guardrails::an_unread_pool_counter_yields_no_utilization` | 读不到的计数器不出利用率，CLI 侧同样断言 |
| 诊断上界 | `pool_counts_alone_cannot_reach_a_diagnosis` / `thread_only_evidence_is_capped_by_the_spec_ceiling` | 只有池计数不足以出诊断；仅线程证据时置信度封顶取规范值 |
| 证据要求 | `contention_cause_needs_an_evidence_reference_not_just_a_claim` | 竞争成因必须带 `EvidenceRef`，无证据不进结论 |
| 饥饿普查 | `starvation_census_covers_every_cause_with_three_state_verdicts` / `measured_counters_move_a_cause_out_of_the_insufficient_bucket` | 每个成因三态判定，实测计数才能把它移出 insufficient 桶 |
| 原文保留 | `pool_type_normalization_keeps_the_original_text` | 池类型归一后保留原文，归一不得丢信息 |

## 4. 测试数据版本

`tests/fixtures/threaddump/GD-S01~S10` + `domain` 侧 `ThreadPool` 构造样本（`crates/analysis-thread/tests/common/`）；`INDEX.csv` 逐条 sha256 可复算。

## 5. 测试环境

Darwin 26.7.3 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`；池指标来自本机 JDK 21 实采 dump 的 `pool` 段与构造夹具。

## 6. 性能数据

池序列按快照线性处理，未做 10³+ 池 / 10⁴+ 快照的规模曲线（同 D-90 族）。预算杠杆沿用 `task`/`kernel` 既有通道，超预算显式 Partial。

## 7. 已知限制

1. **dump 载体给不出 `completedTaskCount`**：真实池计数器多数只在 JMX/JFR 里，本包在纯 dump 输入下的可判面因此窄于 `JPA-04-007` 全集——已按三态（observed / indeterminate / absent）如实分区，未把「无数据」写成「无问题」。
2. 饱和度阈值需用户或规范声明，本轮没有引入默认阈值。
3. 池的规模实测基准（产品侧 `resource_budget.rs`）未建（⇒ P6 清单 §4.2）。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。「缺值 ≠ 零」「单快照无趋势」「无阈值不升格结论」三条是本包的实质风险面，各有库内 + 黑盒双侧断言，满足 §16.3 第 5/6/7 条。零新增外部依赖。
