# WP-P2-003 事件与时间模型 —— 验收证据

依据 `JPA-09-002` §16.2；实现清单 §7 `JPA-WP-P2-003`：Unified Event / Event Time / Collection Time / Processing Time / Source Time / Clock Metadata / Time Uncertainty。规范来源 `JPA-02-012` §8、`JPA-02-011`、ADR-002 D3。

## 1. 代码版本

Git `7b52afaf2f2a5c10a23722e72ef3215b107e679`（main）+ 未提交工作区改动，workspace `0.3.0`。实现位于 `crates/domain/src/{event,temporal}.rs` + `crates/kernel/src/timestamp.rs`；落库通道为 `entity_store` 的 `event_record` 映射。

## 2. 构建结果

五步门禁 PASS（`docs/reports/evidence/20261129T153953Z/`）。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 契约 | `wp_p2_003_unified_event_roundtrip`、`wp_p2_003_timeline_and_window_roundtrip` | UnifiedEvent / EventTimeline / ObservationWindow 往返无损；`event.timestamp_is_semantic()` 断言事件时间必带尺度标签 |
| 基数 | `event_category_matches_jpa_02_012_s8_8`、`temporal_enumerations_are_frozen`、`cross_enum_consistency_invariants` | 事件类别与 §8.8 原文同名同数；时间枚举冻结；跨枚举一致性不互相打架 |
| **集成（四时间分离）** | `wp_p2_003_unified_event_keeps_the_four_times_separate` | 写入后 `event_time = T0`、`collection_time = T0+500` 各自成列，`ingestion_time` 断言为 **NULL**；`event_type` 落 `GC_EVENT` 标签；`attributes_json` 按 `EventPayload` 原契约读回且**单位标签 `ms` 未丢失** |

实现清单七项对照：Unified Event（`UnifiedEvent` 十四字段含 `provenance`/`traceability`）、Event Time / Collection Time / Processing Time + Ingestion Time（`EventTimeline{event_time, collection_time, ingestion_time, processing_time, event_uncertainty, ingest_lag}`，`temporal.rs:310`）、Source Time（`TimeOriginKind::OriginalEventTime` 标注时间出处）、Clock Metadata（`Timestamp{clock_domain, time_scale, precision, uncertainty, provenance}` + `ClockDomain/ClockMapping` 表）、Time Uncertainty（`TimeUncertainty` + `Confidence`）。

## 4. 测试数据版本

夹具：`jdk.GarbageCollection` 事件（来源 `app.jfr`，`SourceKind::Jfr`）、载荷 `pause_ms = 412 (ms)`、`RawUnit::Millisecond` + `TimeScale::UnixTime`。真实夹具侧由 `tests/fixtures_real.rs::gd002_gc_log_satisfies_every_index_clause` 等提供 GC 事件实例。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-domain -p jpa-data-access --all-features`。

## 6. 性能数据

未做基准。跨钟域换算与不确定度计算为纯函数，热路径实测随 P4 查询规模一起做。

## 7. 已知限制

1. **`Timestamp::compare()` 的钟域映射只覆盖两类**（epoch 墙钟与 JVM uptime），PTP/NTP 校正状态未建模——跨主机对齐目前有明确的「不可判定」返回，不做静默近似。
2. `ingest_lag` 由采集层算出并落库，本层不推导；因此导入管线未接入时该字段为空。
3. `EventPayload` 的 `unknown_keys` 保留未知键但不解释其语义，属性级类型信息（除 `AttributeValue` 五形外）依赖来源格式。

## 8. 验收结论

**ACCEPTED**。四时间分离是 ADR-002 D3 的核心裁定，也是最容易在落库时被合并成「一个 timestamp 列」的语义；本包用库层断言（三个时间各自成列、第四个保持 NULL、载荷单位不丢）证明语义贯通到了存储，而不仅在类型定义里。负例（不兜底 `ingestion_time`）满足 §16.3 对关键语义一致性的要求。
