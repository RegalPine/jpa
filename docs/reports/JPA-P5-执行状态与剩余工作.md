# JPA-P5 执行状态与剩余工作

> 本文记录 P5 Spec 在当前研发窗口内的交付进度、已提交的 Stage 与仍需推进的 Stage。
> 目的：为下一轮接手提供「可复算 + 可继续」的现场，避免重复摸索。

## 1. 已提交 Stage（HEAD 起算）

| Stage | Commit | 主题 | 关键交付 |
|---|---|---|---|
| 0 | `2335432` | 入口门禁补齐 | GD-P10/GD-P11 双臂 HPROF 夹具 + POC-04 / POC-09 实验报告 + `tests/golden/memory/*.yaml` + `quality-gate.sh` 4 步新增 |
| 1 | `2780b81` | 脚手架 | `parser-hprof` / `analysis-memory` / `analysis-gc` 三 crate 建档 + 五处架构接线 + `builtin 4→5` + 门面重导出 |
| 2 | `ba109f7` | domain 本体 | `crates/domain/src/memory.rs` + `gc.rs` + 结构守卫 + `enum_cardinality` / `serde_contract` 登记 + `ComparisonDimension::HeapDumpFormat` 加性扩 |
| 3.1 | `589eef3` | parser-hprof 骨架 | `identifier.rs` + `records.rs` + `heap_records.rs` + `index.rs` + `detector.rs` + `stream.rs`（两遍扫描）+ `src/tests.rs` 22 例 |
| 3.2/3.3 | `7e50c2f` | 落库侧 + 存储选型 | `entity_store/hprof.rs` 三条 EntityMapping impl（HeapObject/GcRoot/HeapGraphSnapshot）+ `tests/real_dump.rs` 双臂真件 6 例 + `docs/adr/JPA-ADR-007` + 两处段边界 bug 修复 |

Stage 3.2 的段边界 bug 值得单列——真件（GD-P10 JDK 21 / JDK 8 双臂）跑通前**必须**先修：

1. `stream.rs::walk_segment` 的 `pull(GROW_STEP)` 越过段边界把下一段头部吸进窗口，
   段尾 drain 剩 N 字节被 `window.clear()` 抛掉，顶层流随后在 `tag 0x00` 处错位；
   修复：**新增 `pull_capped(want, remaining)`**，以 `remaining - window.len()` 为硬上限。
2. `stream.rs::instance_field_bytes` 的 `instance_data_length` 字段读错位置
   （`prefix..prefix+4` 而非 `prefix-4..prefix`），真件里所有 INSTANCE_DUMP 只展开
   1 个字段；修复：偏移回退一位。
3. `§6.5 Checkpoint::label` 六项字段名未逐字对齐规范（`segments/objects/edges/bytes/budget/issues`
   vs 原 `offset/records/stage/partitions/dataset/validation`）；修复：扩 Checkpoint 结构 +
   委托 `HprofIndex::budget_used`。

修完后 workspace 全绿（`cargo test --offline --workspace --release` + `clippy --all-targets -D warnings` + `fmt --check`）。

## 2. 未启动 Stage 与规格锚点

Spec 文件 `JPA_P5_内存与GC深度分析_605d66dd.md` §Stage 4~7 全部**未落地**，具体清单：

### Stage 4 — EPIC-P5-02 对象图与引用路径

- `crates/analysis-memory/src/graph.rs`（WP-P5-005）：CSR 紧凑图 + 虚拟超级根 +
  `ReachabilityPolicy` 三档入口 + `budget::max_nodes` 保守口径预检 + 悬空对账 + 降级 verdict。
- `crates/analysis-memory/src/paths.rs`（WP-P5-006）：对象 → GC Root 路径查询
  （nearest / all / to_root_group）+ 排除引用链 + 环检测（不可无限遍历）+ 多解显式声明。
- `crates/analysis-memory/tests/{graph,paths,resource_budget}.rs`。

**入口约束**（写错就是静默错数据）：
- 虚拟超级根固定 idx=0；所有 GC Root 都是它的直接子；
- 不可达对象**不静默丢弃**——`nodes` 保留、不进 CSR 边表、直方图计数含之；
- 边数 ≠ 对象数；四分解 `instance_field + object_array + static_field + class_link`
  由 parser 层 `EdgeCounts` 提供 raw，本层只信 raw 并对账 resolved / dangling；
- 16 GiB 保守口径 153 B/节点 → 上限 ~1.12×10^8 节点。

### Stage 5 — EPIC-P5-03 支配树、热点与泄漏候选

- `crates/analysis-memory/src/dominator.rs`（WP-P5-007）：Lengauer-Tarjan 十步 + 九变量 +
  支配不变量断言（`idom` 无环、`retained ≥ shallow`、可加性、`Σ 子树 ≤ 总 shallow`）+
  Retained Size 两口径（含/不含数组内容）。
- `crates/analysis-memory/src/hotspot.rs`（WP-P5-008）：类直方图 / 实例数 / Shallow 合计 /
  大对象 / 大集合 / ClassLoader 保留量 Top-N 固定堆 + `jcmd GC.class_histogram` 活体对照。
- `crates/analysis-memory/src/leak.rs`（WP-P5-009）：**只出 LeakCandidate 永不出「泄漏」结论**；
  候选理由 / 证据链 / 置信度 / 反证条件逐条随输出；`Finding` 走 `domain::finding` 既有载体。
- 测试：`golden_dominator.rs`（与 `tests/golden/memory/*.yaml` 逐数字对账）、
  `retained_crosscheck.rs`（与 `.scratch` 的 Python 参考实现比 idom/retained）、
  `hotspot.rs`、`leak_candidates.rs`（含「快照不足以断言历史」负例）。

### Stage 6 — EPIC-P5-04 GC 深度分析（可与 Stage 4/5 并行）

- `crates/analysis-gc/src/metric.rs`（WP-P5-010）：Allocation Rate / Promotion Rate /
  Occupancy / Cause 四组指标；分母与统计窗口显式声明；按收集器（Serial/Parallel/G1/ZGC）
  分臂出数，不合并（词汇差异 → 跨收集器不可比）。
- `crates/analysis-gc/src/efficiency.rs`（WP-P5-011）：Overhead / GC 频率 / 回收效果 /
  与 CPU·线程·延迟的关联。**相关性 ≠ 因果**——只到「同时窗共现 + 证据引用」；
  跨域读 profile 只以 domain 对象为参数，**绝不 `use jpa_analysis_cpu::`**。
- 差分入口：GC 前后 / 两个 dump / 两个窗口，先取 `ComparabilityVerdict`，
  `NotComparable` 时只出结论不出数字（复用 P4 `visualization/src/diff.rs` 范式）。
- 测试：`metric.rs`（与 GD-S* 真实 GC 日志对照）、`efficiency.rs`、
  `diff.rs`（不可比负例 ≥ 半数）。

### Stage 7 — CLI 出口、报告、Fuzz 与门禁收口

- **7.1 CLI**：`crates/app-cli/src/main.rs` 新增 `jpa memory analyze` 与
  `jpa gc metrics|efficiency` 子命令；输出沿用 `InspectReport` 风格含
  `confidence_limit` + Partial Result；`tests/memory_analyze.rs` + `tests/gc_metrics.rs`
  与 golden 逐数字对账。
- **7.2 报告**：`crates/application/src/report/` 追加内存报告 + GC 报告（JSON + Markdown，
  含口径 caveat、来源追溯、Partial Result 声明、质量摘要、「快照不证历史」显式免责段）。
- **7.3 Fuzz 第 5 目标**：`fuzz/fuzz_targets/parse_hprof.rs` + `fuzz/seed-corpus.sh`
  hprof 语料段 + `fuzz/corpus/hprof/`；`quality-gate.sh` 的 `FUZZ_TARGETS` 纳入第 5 目标；
  跑 nightly 基线写 `docs/reports/fuzz/P5-Fuzz-基线.md`（含「受控注入 panic 反证预言机有效」）。
- **7.4 门禁轮与 P5 清单**：
  - `scripts/quality-gate.sh --offline --fuzz` 出唯一权威门禁轮（28 步 = 原 24 + 新 4）；
  - 按 §1.2 固定四式统计用例数并归档 `docs/reports/evidence/<ts>/`；
  - 每 Stage 出口跑 `scripts/verify-increment.sh P5Rn <基线>`（**FRESH 判定以 src_digest
    内容哈希优先于 mtime**，O9 纪律）；
  - 新建 `docs/reports/JPA-P5-首轮交付物清单.md`，严格沿用 P4 清单结构
    （§0 裁定 / §1 交付基线 / §1.2 计数四式 / §2 WP 一览 / §4 判定表 / §5 偏差 **D-79 起** /
    §5.3 自审 / §6 证据索引 / §7 纪律偏差 **PD-15 起**）；
  - 周边件同步：`JPA-P1-工作包台账.csv`、`JPA-P0-003-追溯矩阵.md §3.6`、
    `JPA-P0-技术风险登记表.md`（**R-46 起**）。
- **7.5 版本口径**：本轮 `0.5.0` 保持不动，依裁定 §6 **不 bump、不翻转导航**；
  是否宣布 M3=1.0.0 或 0.5.0→1.2.0 跨版属 P5 清单 §1.1 显式裁定项，尚未处理。

## 3. 编号池当前状态

| 编号池 | 已用至 | P5 计划分配起点 | 备注 |
|---|---|---|---|
| D-（合规偏差） | D-86（Stage 0 已登 D-79~D-85） | D-79 | Stage 3 未新增偏差；Stage 4 起若再触发按 D-87 起 |
| PD-（纪律偏差） | PD-15 | PD-15 | 无变化 |
| R-（技术风险） | R-50 | R-46 起 | Stage 0 已实际登记 R-46~R-50 |

## 4. 门禁基线（Stage 3 提交时点）

```
cargo test --offline --workspace --release       → 全绿
cargo clippy --offline --all-targets --release    → 无告警
cargo fmt --all --check                            → 通过
architecture_guard.rs                              → 10 tests pass
                                                    mapped EntityMapping impls = 20（17+3）
                                                    entity_store.rs 集成测试 #[test] = 20
                                                    DOMAIN_TABLES = 46 / ALL_TABLES = 57
parser-hprof real_dump                             → 6 tests pass（JDK 21 / JDK 8 双臂）
```

> **P6 定稿轮的复验指针**（不改上面那批数字——它们与当时的命令输出同源）：上行 `mapped EntityMapping impls = 20（17+3）` 复算为 **21**（`git grep -c 'impl EntityMapping for ' 7e50c2f -- crates/data-access/src` 在该 commit 上已是 21：`entity_store.rs` 18 + `entity_store/hprof.rs` 3），即 **P5 自己少数了一条**；P6 新增 `entity_store/lock.rs` 三条（`LockEvent` / `LockContention` / `ThreadLifecycleEvent`）后为 **24**。同族的两个口径亦已进：`architecture_guard` 10 → **11**（roster 24 → 28）、`DOMAIN_TABLES` 46 → **49** / `ALL_TABLES` 57 → **60**。详见 `JPA-P6-首轮交付物清单.md` §5.3 第 6 条。

## 5. 下一轮接手最短路径

1. `graph.rs` 直接改 `crates/analysis-memory/src/graph.rs`：
   - 从 `data-access::entity_store` 批量迭代 `HeapObject + GcRoot`；
   - 建 `Vec<NodeRecord> + CSR`；
   - 落 verdict 三档（Accepted / Degraded / Rejected）。
2. `paths.rs` BFS 三形态 + 环检测（visited set 而非 max_hops 兜底）+ 排除链参数。
3. `dominator.rs` Lengauer-Tarjan；不变量断言写在 `tests/golden_dominator.rs` 而不是 lib test。
4. Stage 6 可与 4/5 并行，但**不要**跨 crate import；只以 `domain::gc::*` 与
   `domain::memory::*` 为参数。
5. Stage 7 收口一轮：CLI + 报告 + fuzz + 门禁 + 清单——四件事同一 commit。

## 6. 参考

- Spec：`JPA_P5_内存与GC深度分析_605d66dd.md`（plan 文件，严禁编辑）
- Stage 0 门禁裁定：`docs/reports/P5-入口门禁判定与合规偏差.md`
- 存储选型：`docs/adr/JPA-ADR-007-P5内存与GC数据存储分工.md`
- PoC 结论：`poc/reports/POC-04-实验报告.md` / `POC-09-实验报告.md`
- 交付纪律：`docs/reports/JPA-P4-首轮交付物清单.md`（结构模板）
