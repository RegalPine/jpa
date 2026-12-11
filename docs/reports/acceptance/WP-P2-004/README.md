# WP-P2-004 Profile 基础模型 —— 验收证据

依据 `JPA-09-002` §16.2；实现清单 §7 `JPA-WP-P2-004`：Profile Session、Recording、Sample、Weight、Stack、Frame。规范来源 `JPA-02-003`。

## 1. 代码版本

Git `7b52afaf2f2a5c10a23722e72ef3215b107e679`（main）+ 未提交工作区改动，workspace `0.3.0`。实现位于 `crates/domain/src/profile.rs`；落库通道 `entity_store` 的 `profile_session` / `profile` / `profile_sample_index` 三表映射。

## 2. 构建结果

五步门禁 PASS（`docs/reports/evidence/20261129T153953Z/`）。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 契约 | `wp_p2_004_profile_objects_roundtrip` | ProfileSession/Recording/Profile/Sample 走 `assert_contract`（往返无损），Stack 与 SampleWeight 走子对象往返 |
| 基数 | `profile_type_matches_jpa_02_003_s5`、`profile_quality_dimension_matches_jpa_02_003_s16_1`、`profile_supporting_enumerations_are_frozen` | Profile 类型九类、质量维度九类与 §5/§16.1 原文同名同数 |
| **集成** | `wp_p2_004_profile_objects_roundtrip_through_sqlite` | 会话/样本写入 SQLite 读回 `==`；`session_status` 断言落 **`CREATED`**（通用 `status` 列与专有 `session_status` 列同源） |

实现清单六项对照：Profile Session（`ProfileSession{session_id, target_runtime_id, profile_type, start_time, end_time, requested_duration, actual_duration}`，`profile.rs:1412`）、Recording（`Recording{recording_id, session_id, profiler}`）、Sample（`Sample{sample_id, recording_id, at, weight, raw_event_type}`，`raw_event_type` 为空即构造失败）、Weight（`SampleWeight::raw(12.0, WeightUnit::Millisecond, WeightSemantics::CpuTimeEstimate)` —— **数值 + 单位 + 语义** 三元组，禁止裸浮点）、Stack（`Stack{stack_id, recording_id, depth, stack_status}` + `push_frame`）、Frame（`Frame::new("f-1", 0, FrameType::MethodFrame)`）。

## 4. 测试数据版本

夹具：`CpuSampling` 会话、`async-profiler` 记录、`jdk.ExecutionSample` 样本（权重 12.0 ms / CpuTimeEstimate）、深度 1 且状态 `Complete` 的两帧栈。真实数据侧由 POC-06 与 `fixtures_real` 提供 Profile 载体。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-domain -p jpa-data-access --all-features`。

## 6. 性能数据

未做采样聚合基准。100 万行级列式写入的实测**只在 POC-07**（`poc/poc-07-storage`）——`columnar_roundtrip` 的用例规模是 64~640 行（属 WP-P2-009 范围），不得引用为本包的行级基准。

## 7. 已知限制

1. **`Profile` 不携带会话身份**：领域定义里 `Profile{profile_id, target_runtime_id, ...}` 无 `session_id` 字段，因此从 Profile 反查会话只能经 `Sample → recording_id → ProfileSession`。本轮**未**把 `profile_name` 之类字段塞进 `profile_session_id` 列来伪造这层关系；该缺口作为已知限制登记（写映射代码内也留了注释说明）。
2. `Stack`/`Frame` 未提升为独立表映射：栈是样本的内嵌结构，走 `metadata_json` 与列式 `stack_frame` 两条路，SQLite 侧不做帧级过滤（帧级过滤属 P4 火焰图）。
3. `WeightSemantics` 只做语义标注，不做跨语义换算（如 cpu-time-estimate → wall-clock）。

## 8. 验收结论

**ACCEPTED**。六项清单齐备且权重三元组、样本原始事件类型非空这两条硬约束由构造函数强制（无法构造出违规对象），叠加 SQLite 往返与状态标签同源断言。§7 第 1 条是**领域定义自身的限制**，已如实登记而非用伪映射掩盖。
