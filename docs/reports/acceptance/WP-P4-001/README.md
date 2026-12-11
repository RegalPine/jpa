# WP-P4-001 Profile Adapter —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §9 `JPA-WP-P4-001`（实现外部 Profile 数据接入）为准。**本轮展开范围经计划 §Stage 2.2 显式裁定**：只交付「**文件形态**的来源→统一模型适配」，`JPA-03-006` §4.4 的在线 `ProfilerAdapter`（start / stop / status）属 P7 `collector-profiler`，且 `JPA-09-005` §4.5 明令 Profiler Adapter / Profile Parser / Profile Analyzer 三者不合并。规范来源 `JPA-02-003` §18、`JPA-03-006`、`JPA-07-004`。

## 1. 代码版本

Git `f35bc41`（main）+ P4 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/data-access/src/entity_store/profile.rs`（1 636 行，`ParsedRecord → domain::profile::*` 来源映射 + `sample_from_parts` 共用构造门）；落库通道 `crates/storage/src/sqlite/migration.rs:212/217`（`profile_sample_index` 与 `stack_trace` 各加 `recording_id` / `dataset_id` 提升列）；`EntityMapping for ProfileSession/Profile/Sample` 沿用 P2 既有实现（`entity_store.rs:751-792`），本轮新增 `EntityMapping for Stack`。

## 2. 构建结果

唯一 P4 门禁轮 `docs/reports/evidence/20261202T054051Z/`（`scripts/quality-gate.sh --offline --fuzz`）。本包直接目标：**`crates/data-access/tests/entity_store.rs` 17 passed**（P2 的 14 + P4 的 3）、`jpa_data_access` lib 53；全库同轮 1 843 passed / 95 目标 / 5 ignored / 0 failed（计数口径见 `JPA-P4-首轮交付物清单` §1.2）。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| collapsed 来源落库往返 | `wp_p4_001_collapsed_profile_objects_roundtrip_through_sqlite` | Session / Recording / Sample / Stack / Frame 真的写进 SQLite 再读回并逐列对账，含 `recording_id` / `dataset_id` 提升列非空 |
| 真实夹具端到端 | `wp_p4_002_real_collapsed_fixture_normalizes_into_the_store_without_loss` | 输入是 `tests/fixtures/profile/GD-P12-*/raw/cpu.collapsed`（860 B / 17 行），落库后样本数、权重合计、栈数与 `INDEX.csv` 的 `expected_summary` 一致，**不丢不重** |
| 单一真相收敛 | `wp_p4_001_the_shared_sample_gate_holds_for_both_sources` | collapsed 路径与 `entity_store/jfr.rs` 的 `jdk.ExecutionSample` 路径共用同一个 `sample_from_parts`：两来源构造出的 `Sample` 在单位、语义、线程归属三个维度上受同一道门约束（任一侧偷改即红） |
| 归属写入 | 同上 + `jfr_normalization.rs` 回归 | `Scoped` 归属在写路径上落列，读路径按 `dataset_id` 取数不需要解 `metadata_json`（这是 `AggregationContext::may_sum_with` 的「同 Recording」判据不退化成全表扫的前提） |

## 4. 测试数据版本

`tests/fixtures/INDEX.csv` 的 **GD-P12**（`collapsed_stack_count==17;collapsed_weight_total==385;collapsed_stack_depth_max==50`）与 **GD-P13**（`7 / 2350 / 3`），状态列已由 `PLANNED` 改 `VERIFIED/COLLECTED` 并带 size + sha256；期望值同时落 `tests/golden/profile/GD-P12.yaml` / `GD-P13.yaml`。JFR 侧真实臂沿用已入库的 `GD-S02`（≥10 371 条 `jdk.ExecutionSample`）。

**Mock/合成数据的角色（`JPA-09-002` §16.3）**：`profile_session()`（`:271`）、`collapsed_context()`（`:1061`）、`profile_event()` / `profile_sample()`（`:1073/:1098`）是**测试内的构造辅助**，只用于「字段落列 / 归属写入」这类结构断言；本包关于「真实数据接入」的结论一律由 `wp_p4_002_*` 从磁盘读 GD-P12 原文得出，构造件不得也不曾被拿去充当「接入正确」的唯一证据（§16.3 第 4 条）。

## 5. 测试环境

Darwin 25.6.0 arm64（`sw_vers` 26.7.3）；rustc 1.99.1；`cargo test --offline -p jpa-data-access --all-features`，真实 SQLite（非内存桩）。夹具采集环境为 Temurin JDK 21.0.13 / HotSpot / arm64，`profile_type` 标记为 `synthetic`（合成 collapsed，见 §7 第 2 条）。

## 6. 性能数据

同轮日志：`tests/entity_store.rs` 17 用例合计 **0.30 s**（含三次建库 + 往返）。这是写读对账的开销量级参考，**不是导入吞吐基准**；1M 样本级的流式上界由 `crates/analysis-cpu/tests/resource_budget.rs`（`#[ignore]`，由 `scripts/baseline.sh` 调）与 POC-10 的资源档承担。

## 7. 已知限制

1. **在线采集适配未交付**（属 P7）：本轮没有 `ProfilerAdapter::start/stop/status`，`JPA-03-006` §4.4 的采集侧接入不进本包结论；用户可见能力只有「已有 Profile 文件的接入」。
2. **collapsed 载体不含事件类型与单位**：`profile_type` 与权重单位必须由调用方声明（`--profile-type` / `--weight-unit`），未声明即降级为 `UNDECIDED` 并写进报告 `confidence_limit`——这不是适配器的能力缺口，而是 collapsed 格式的客观信息量（⇒ 清单偏差 **D-56**）。
3. **栈走独立 `STACK_TRACE` 批量通道**，与 `entity_store/jfr.rs:340` 已登记的限制同源；单条样本无法自带完整栈。
4. 无 async-profiler 真实产物（本机无该二进制），`POC-05` 相应臂记 `NOT_RUN`，接入语义的独立证据只有 GD-S02 的 JFR 臂（⇒ `POC-05-实验报告.md` §12、清单 §3）。

## 8. 验收结论

**ACCEPTED（带 §7 限制，范围按 §本文开头的项目内裁定）**。判定关键在 §16.3 第 4/7 条：真实夹具端到端用例从磁盘读 GD-P12 原文落库并对账到数字，而「两来源共用构造门」把 collapsed 与 JFR 的 `Sample` 规则钉在同一处，杜绝两套构造规则分叉——这正是 WP-P4-001「独立适配器」的收敛点：**多来源、一契约**。在线采集缺口逐行写在 §7 第 1 条并指向 P7，不沉默（⇒ 清单 O2 纪律）。
