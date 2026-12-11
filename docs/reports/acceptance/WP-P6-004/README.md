# WP-P6-004 锁事件规范化 —— 验收证据

依据 `JPA-09-002` §16.2；包名取该规范 §11 `JPA-WP-P6-004`（统一 Monitor、Synchronizer 和锁等待事件）。规范来源 `JPA-04-007`（GAP-1 定稿稿）锁事件归一节、`JPA-02-006`、`JPA-03-007`。**本包是 WP-P6-005/006 的前置，三源归一口径的唯一出处。**

## 1. 代码版本

Stage 4 commit `7936afb`（main）；域实体与枚举在 Stage 2 commit `69b89b6`（`crates/domain/src/lock.rs`）。实现位于 `crates/analysis-lock/src/normalize.rs`（11 例）。四种 dump 形态（`waiting to lock` / `locked` / `parking to wait for` / `waiting on`）**各自保留形态**，只在语义层归一事件类型，绝不塌成一个。

## 2. 构建结果

唯一 P6 门禁轮 `docs/reports/evidence/20261203T161148Z/`。本包直接目标：**`jpa_analysis_lock` lib 32 passed**（normalize 11 例在内）+ `jpa_domain` lib 266 passed + `tests/enum_cardinality.rs` 26 例、`tests/serde_contract.rs` 19 例内的锁枚举 + `jpa_data_access` `entity_store.rs` 23 例内的 `LockEvent` 往返 + CLI `jpa lock contention|graph` 黑盒。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 形态不塌缩 | `the_four_dump_forms_do_not_collapse_into_one` | 四种文本形态归一后仍可区分（归一不得抹掉来源差异） |
| ABSENT 语义 | `a_missing_ownable_section_is_absent_not_zero` | `jstack -l` 缺 ownable synchronizers 段读 **ABSENT**，不是「持有 0 个」 |
| 已知空 vs 缺 | `known_empty_is_an_observation_not_a_gap` / `an_absent_reason_of_known_empty_does_not_lower_completeness` | 「明确为空」是观测，「没写」是缺口，两者完整度影响不同 |
| 他源透传 | `jfr_events_pass_through_without_reclassification` | JFR 锁事件不做二次分类（已有类型权威），避免两套归一打架 |
| 未知不丢 | `unrecognized_lines_keep_the_raw_text_and_are_counted` | 未识别行保留原文并计数，`unsupported_line_count` 可复算 |
| 地址不造身份 | `an_address_without_an_identity_is_not_invented` | 只有 `0x…` 地址而无对象身份时不虚构 lock_id |
| 快照无语义 | `snapshot_lines_never_carry_a_duration` | dump 的等待行**给不出时长**，归一层绝不填 duration（时长只在 WP-P6-005 由快照间隔推断） |
| 可追溯 | `every_event_carries_a_locator_pointing_at_the_lock_line` | 每条事件带指回锁行的 locator（§16.3 第 7 条硬要求） |
| 通道诚实 | `no_hprof_channel_exists_in_the_three_sources` | 明确断言 HPROF 不参与锁事件供给，不留「以后能接」的暗示 |
| 冲突拒绝 | `conflicting_lock_identities_make_the_graph_unusable` | 同一锁的身份冲突时宣布图不可用，不挑一个继续 |

## 4. 测试数据版本

`tests/fixtures/threaddump/GD-S01~S10`（含无 `-l` 段的负样本臂）；`GD-S07` 双臂 19 条归一事件（8 wait + 11 hold）已作为 golden 数字入账 `tests/golden/thread/GD-S07-deadlock-wait-graph.yaml`。

## 5. 测试环境

Darwin 26.7.3 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`；文本形态样本来自本机 JDK 21 实采与 POC-11 采集件。

## 6. 性能数据

单遍行扫描 + 线性表匹配，未做 10⁵ 行级 dump 的实测曲线（同 D-90 族）；`unsupported_line_count` 与预算超限的降级路径有断言、无时延数。

## 7. 已知限制

1. **归一等级上限 CANDIDATE**：`GD-S07` 实测 `normalization_grade_ceiling = CANDIDATE`——文本载体不能给出锁对象的稳定身份，故本包输出永远是候选级，不得被读成确定性归一。
2. AQS/`OwnableSynchronizer` 的识别依赖 `-l` 段存在，缺段时相关事件不进图（§3 第 2 行钉住 ABSENT）。
3. JFR 与 dump 的混合输入本轮只在库内用例覆盖，CLI 侧未提供混装入口。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。四类形态、ABSENT/known-empty/absent-reason 三态、可追溯 locator、身份冲突拒绝各有显式用例；满足 §16.3 第 5/6/7 条。零新增外部依赖。
