# WP-P5-006 对象引用路径查询 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §10 `JPA-WP-P5-006`（从对象到 GC Root 的引用路径查询）为准。规范来源 `JPA-04-005` §2.6（Reference Path）、§2.7（Retaining Object）。

## 1. 代码版本

Git `3327fc0`（main）+ Stage 7 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/analysis-memory/src/paths.rs`：`nearest` / `all` / `to_root_group` 多形态查询、排除引用链（excluded references）、**多解与最短路径歧义显式声明**；`AllPathsOptions` 的默认值显式构造（`default_all_paths_options_are_not_zero` 钉住默认上限非零）。消费 WP-P5-005 的图（`u32` CSR），自身无持久层访问。

## 2. 构建结果

唯一 P5 门禁轮 `docs/reports/evidence/20261203T013941Z/`。本包直接目标：**`jpa_analysis_memory` lib 33 passed**（paths 5 例在内）。全库同轮 **1991 passed / 104 目标 / 5 ignored / 0 failed**。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 参数校验 | `all_paths_rejects_zero_max_paths_without_touching_graph` | `max_paths=0` 是参数错误，在触碰图之前拒绝（fail fast 且无副作用） |
| 空图语义 | `nearest_on_empty_graph_returns_unreachable`、`nearest_to_super_root_is_zero_hops` | 空图返回 Unreachable 而不是空路径冒充成功；超级根自身 0 跳 |
| 默认值显式 | `default_all_paths_options_are_not_zero` | 默认选项上限非零（构造件负例防「默认即关闭」退化） |
| 策略一致 | `policy_accepts_matches_domain_admits_included_only` | 查询层的策略接受判定与 domain 的 `ReachabilityPolicy` 相容矩阵一致（单一真相） |
| CLI 出口 | `crates/app-cli/tests/memory_gc.rs::the_policy_knob_is_wired_through_and_rejects_unknown_labels` | `--policy` 旋钮穿透 CLI 且未知标签被拒（不静默回退默认） |

## 4. 测试数据版本

内联测试用 `crates/analysis-memory/tests/common/mod.rs` 构造图（含环 / 多父 / 排除链 / 无路径四类构造面）；CLI 黑盒用 `tests/fixtures/hprof/synthetic/synthetic-h0-id8.hprof`。**Mock/合成数据的角色（§16.3）**：构造图从 domain 对象组装。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`（门禁轮 04 步）。

## 6. 性能数据

路径查询的规模档实测未做（同 **D-90**）：环防悬挂由 `cycle_does_not_hang`（dominator 侧构造环）与路径 DFS 的访问集保证，但「10 万节点图的最短路径时延」无数字。B 臂（数据集回读）未实装（⇒ **D-87**），大图查询的端到端延迟没有可测通道。

## 7. 已知限制

1. **多解歧义显式声明而非择优**：`all` 形态返回全部路径，`nearest` 形态在多解时报告歧义——没有「自动挑一条最可信」的启发式。
2. 排除链只在查询时生效，不修改图结构（幂等可复现）。
3. `to_root_group` 按 Root 类型分组返回，不做「最优 Root」排序（无启发式，与 leak.rs 的候选制同为「只输出事实」语义）。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。判定关键在 §16.3 第 5/6/7 条：零参数、空图、默认值、策略一致四类边界各有显式断言；环不悬挂由 dominator 侧环负例 + DFS 访问集双保险；CLI 旋钮穿透有黑盒用例。零新增外部依赖。

## 9. 后续轮补记（2026-12-13 · P10 内存链规模画像）

本包的三形态已进入规模曲线采面，但**结论只能写到「库能力」一层**：全仓 `crates/*/src` 内
`nearest_path` / `all_paths` / `to_root_group_paths` **零产品调用方**（产品入口
`MemoryService::analyze` 七步不含路径查询）⇒ 该曲线量的是库能力而非产品路径（⇒ **D-402**，
同 **D-64** 的「零产品消费者」先例）。

- 测量行住 `crates/analysis-memory/tests/resource_budget.rs` 的 `synthetic_scale_ladder_measured`
  用例（stage 值 `paths_nearest` / `paths_to_root_group` / `paths_all`，前缀 `paths_`），
  落 `docs/reports/baseline/memory-scale.csv`。判读件把这部分摘出瓶颈决策面：
  **表 1 的「参与下一步决策」列逐行标「否（D-402 无产品调用方）」、表 6 第 5 条命中**
  （首版误写成「表 5」——表 5 是跨轮噪声表，不背这个职责）。
- **换轴是本轮新增的一条读法约束**：若占比分母仍含 `paths_*`，它就通过分母参与决策——
  N3 档 `paths` 占该组 Σ 的 **99.2%**，于是产品链路每个 stage 被压到 0.7% 以下，判定表
  第 1/2 条永远不会命中。现口径另出一份「产品链路 Σ」（剔 `paths_*` 与 `parse_stream`
  差分臂）⇒ 详见 `docs/reports/baseline/P10-内存链规模画像.md` §4 与 **PD-134**。
- 本轮实测（不参与决策，仅作库能力记录）：`paths_to_root_group` 162 034.8 ms（N3，指数 1.33）、
  `paths_nearest` 12 222.6 ms（N3，指数 1.36）；真件侧两行 79.1 / 29.5 ms，比同档产品四段
  之和（27.5 ms）还多 **3.9×** ⇒ 一旦这三形态进入产品入口，路径查询会立即成为第一成本项。
- `all_paths` **不进大档**：`AllPathsOptions::DEFAULT` 是 max_hops=32 / max_paths=100，大档
  的 DFS 成本由这两个上限而非图规模支配，数字不可解释；只在最小档跑（实测 5 272.8 ms，
  Q=10）并把上限写进 note。
- 本轮未改变 §7 任何一条限制，也未新增产品调用方；路径查询何时进产品入口属 P6/P7 的判范。
