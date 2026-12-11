# WP-P5-010 GC 指标体系 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §10 `JPA-WP-P5-010`（Allocation Rate、Promotion Rate、Pause 和 Heap Occupancy）为准。规范来源 `JPA-04-006` §4~§5（标准化字段 + 原始数据保留）、`JPA-02-005`。

## 1. 代码版本

Git `3327fc0`（main）+ Stage 7 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/analysis-gc/src/metric.rs`：Allocation Rate / Promotion Rate / Occupancy / Cause 四组指标；输入是 `entity_store/gc_log.rs` 已落库事件 + `parser-jfr` 的 `jdk.GarbageCollection`（`normalizer.rs:125` 已归 `EventClass::GcEvent`）；**分母与统计窗口显式声明**（P4 metric.rs caveat 纪律）；跨收集器**按收集器分臂出数，不合并**（Serial/Parallel/G1/ZGC 词汇差异，既有 ZGC 踩坑结论）。

## 2. 构建结果

唯一 P5 门禁轮 `docs/reports/evidence/20261203T013941Z/`。本包直接目标：**`jpa_analysis_gc` lib 15 passed**（metric 4 / efficiency 3 / diff 5 / lib 3）+ CLI 黑盒 `gc_metrics_splits_arms_by_family_and_discloses_unknown` / `gc_metrics_empty_window_is_data_incomplete_not_zero`。全库同轮 **1991 passed / 104 目标 / 5 ignored / 0 failed**。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 分臂 | `classify_collector_handles_known_families` | 收集器归族表逐族验证（Serial/Parallel/G1/ZGC + Unknown） |
| 分位数 | `percentile_95_is_monotonic_and_bounded` | p95 单调且有界（不做外推） |
| 空语义 | `weighted_mean_of_empty_is_none_not_zero`、`empty_events_yields_zero_total_bundle` | 空事件的均值是 None 不是 0（0 与「无数据」两态分立）；空事件的总包为零值合法态 |
| CLI 分臂 | `gc_metrics_splits_arms_by_family_and_discloses_unknown` | 合成 GC Log 的 G1 臂出现 + 识别不了的记录落 **Unknown 臂，绝不默认 Serial**（`families.contains(&"G1")` / `families.contains(&"Unknown")` 双断言） |
| CLI 空窗 | `gc_metrics_empty_window_is_data_incomplete_not_zero` | 空窗口退出码 DATA_INCOMPLETE + caveat 明示「事件样本 = 0」（不冒充 0 值成功） |

## 4. 测试数据版本

CLI 黑盒用 `tests/fixtures/` 的合成 GC Log（G1 臂 + 无法识别记录混排，`gc_metrics_splits_arms_by_family_and_discloses_unknown` 的输入）；库内测试用构造事件序列；`GD-S*` 真实 GC 日志对照面由 P3 的 `jpa_parser_gc_log`（28 例）与 `gc_log_normalization.rs`（14 例）在**同一轮**覆盖（指标侧消费其落库产物）。**Mock/合成数据的角色（§16.3）**：合成日志是 GC Log 格式的正常路径产物，期望值与解析器无关。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`（门禁轮 04 步）。

## 6. 性能数据

指标计算是单遍事件流聚合，规模档无独立实测（同 **D-90**）；`gc_log_normalization.rs` 14 例实耗 13.84 s（真实 GD-S02 日志解析占大头，属 parse 层）。指标侧无独立时延数字。

## 7. 已知限制

1. **Promotion Rate 的分母口径只有 GC 日志自报字段**：无 `-XX:+PrintPromotionFailure` 类增强字段时的降级路径在 caveat 文案里声明，不推断。
2. **跨收集器不出合并数字**（分臂纪律）：跨族比较必须由调用方显式选择两臂——不提供「全收集器平均暂停」这类伪指标。
3. Allocation Rate 只在有 allocation 事件的收集器（G1/ZGC 的 TLAB 计数）上有值，Serial/Parallel 臂该指标为 None（如实标注，不是 0）。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。判定关键在 §16.3 第 5/6/7 条：归族表、分位数有界性、空语义三态（None/零包/DATA_INCOMPLETE）各有显式断言；Unknown 臂纪律（绝不默认 Serial）在库内与 CLI 黑盒双侧钉住；分母与窗口的 caveat 走 P4 metric 同款纪律。零新增外部依赖。
