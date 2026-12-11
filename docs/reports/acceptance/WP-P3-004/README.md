# WP-P3-004 JFR 元数据与事件规范化 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §8 `JPA-WP-P3-004`（统一 JVM、线程、方法、时间和事件来源信息）为准，本轮按计划 §8 以**八类事件规范化**为可验收范围：八类到统一性能模型的映射、样本与事件的类型分离、未命中显式表态、落库写路径。规范来源 `JPA-02-012`（统一性能数据模型）、`JPA-01-002`、ADR-002、ADR-005 D5/D7。

## 1. 代码版本

Git `25ce913` + Stage B 未提交工作区改动。workspace `0.5.0`。实现位于 `crates/data-access/src/entity_store/jfr.rs`（分类表 + `MAPPING_VERSION = "jfr-normalize/1"` + `planned_categories()`），写路径接 `crates/data-access/src/entity_store.rs` 的 `StorageSink`，领域对象来自 `crates/domain`（`UnifiedEvent` / `Sample` / `UnsupportedJfr`）。

## 2. 构建结果

唯一 Stage B 门禁轮 `docs/reports/evidence/20261201T095850Z/` 全 PASS。本包直接目标：**`tests/jfr_normalization.rs` 9 passed**、`jpa_data_access` lib 19、`tests/import_e2e.rs` 9（含 `normalized_jfr_events_and_samples_reach_the_database`）、`tests/entity_store.rs` 14；全库定稿 1 403 passed / 74 目标 / 3 ignored / 0 failed。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 八类落位 | `each_planned_category_has_its_own_domain_home`、`every_event_class_has_a_declared_destination`、`planned_gc_category_list_covers_the_four_named_items`（GC 侧同族） | 计划 §8 的八类逐类有归属：GC / 线程 / 锁 / 类加载 / Safepoint / JIT 走 `UnifiedEvent` + `EventCategory`，CPU 采样与分配走 `Sample` + `SampleType`；分类表是代码里的常量清单而非口头约定，用例按清单逐条遍历 |
| 类型正确性 | `samples_carry_units_and_do_not_invent_attribution`、`events_keep_their_own_time_semantics_and_traceability` | 样本不塞进事件表：`JPA-02-003` §5.5/§18.3 要求样本自带权重与单位语义；时间语义按事件原样保留（不做统一化抹平） |
| 显式表态 | `unmapped_structural_and_broken_records_become_explicit_unsupported`、`parser_and_entity_store_classifications_must_agree`、`payload_contract_mismatch_becomes_a_quality_row` | 未命中/结构性事件/解坏记录三类一律产出 `UnsupportedJfr`（`UNSUPPORTED_CODE = JFR_EVENT_NOT_NORMALIZED`），解析器与实体层的分类必须一致，不许一边丢一边计数 |
| 写路径 | `stored_events_roundtrip_through_the_import_row`、`identities_are_derived_from_content_not_randomness`、`normalized_jfr_events_and_samples_reach_the_database` | 规范化结果真的落库并读回等价；身份由内容派生（不用随机 id 造唯一性） |
| **计数闭合** | `gd001_normalization_closes_the_ledger` | 在 GD-001 全量样本上「规范化桶 + 样本桶 + 不支持桶 + 结构事件」= 解析器报出的事件总数，**逐数字闭合**，不是抽样 |

## 4. 测试数据版本

GD-001（JFR 651,633 B，JDK 21 真实录制）作为全量对账基准；GD-S01~S10 的 JFR 场景提供逐类正例；`tests/fixtures/INDEX.csv` 的 `expected_summary` 列是断言的期望值来源（`tests/fixtures/scripts/verify.sh --index` 170 条断言全绿，README §4.4/§4.5 登记 expected_summary 与 pool 峰值口径）。合成 record 仅由 `native/synth.rs` 用于覆盖真实样本里不出现的类别，并在用例里显式说明。

## 5. 测试环境

Darwin 26.6.2 arm64；rustc 1.99.1；`cargo test --offline -p jpa-data-access --all-features`；落库用真实 SQLite（`tempfile::TempDir` 上的工作区布局），非内存替身。

## 6. 性能数据

`tests/jfr_normalization.rs` 9 用例合计 **1.37 s**（含 GD-001 全量规范化 + 落库读回）；`jpa_data_access` lib 19 用例 0.1 s 量级。本轮未做「规范化吞吐 / 每秒事件数」基准——该项属于 `JPA-08-004` 大规模数据分析测试（P8），且需要 WP-P3-002 的调度定参先行（R-32）。因此本 README **不给出规范化开销结论**，只给出正确性证据。

## 7. 已知限制

1. **八类之外的 JFR 事件一律进 `Unsupported`**：JFR 有上百个事件类，本轮只映射计划 §8 列出的八类；`Unsupported` 计数不为 0 是设计结果，但**覆盖率本身**没有目标值（下一轮按分析需要逐类提升）。
2. **分配样本的重放语义未做**：`AllocationSample` 落权重与单位，但 TLAB/outside-TLAB 的区分依赖 JDK 事件字段可用性，跨版本未测（R-36 关联）。
3. **`MAPPING_VERSION` 是字符串常量**，无版本迁移器：分类表变更时历史数据集不会自动重算（数据质量产品化属 WP-P3-011，本轮不做）。
4. **CPU 采样到火焰图的聚合路径不在本包**（WP-P3-004 只管入模型），`Sample` 的栈重建依赖 `stack_trace.rs`，其正确性证据在 WP-P3-003 侧。
5. **JDK 8 臂声明在本包不适用**（计划 §6 硬要求的逐包交代 ⇒ 清单 D-52）：本包输入全部是 JFR 载体，而 `ls tests/fixtures/jfr/` 实测**没有任何 `jdk8-*` 目录**（全部为 `jdk21-darwin-arm64`），JDK 8 的 JFR v0.9 按 **D-48** 显式 UNSUPPORTED——所以「不代表真实 x86 硬件行为」在本包**没有作用对象，而不是漏写**；同理也不得把本包的八类覆盖读成跨 JDK 可用（R-36 / R-38）。
6. **官方 §8 口径的「统一 JVM / 线程 / 方法」分量靠 P2 身份模型承接**：本包只保证 JFR 侧的类/方法引用与线程引用落进已有身份对象（`identities_are_derived_from_content_not_randomness`），未新建 JFR 与 GC Log / Thread Dump 之间的**跨源同一性归并**（属 WP-P3-010~011 与 P4 范围）。

## 8. 验收结论

**ACCEPTED**。判定关键在 §16.3 第 4/6 条与第 7 条：本包最容易被糊弄的两点都有硬断言——一是「八类」由 `planned_categories()` 常量清单驱动逐条遍历（写漏一类就红），二是 `gd001_normalization_closes_the_ledger` 在真实全量样本上做**桶计数闭合**而不是抽样；未映射事件绝不静默丢弃（三处显式表态用例 + 与解析器分类一致性断言）。§7 第 1 条是范围边界，第 2/3 条转入下一轮。
