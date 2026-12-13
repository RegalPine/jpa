# WP-P5-005 对象引用图构建 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §10 `JPA-WP-P5-005`（对象节点、引用边和 GC Root 关系）为准。规范来源 `JPA-04-004` §4、`JPA-04-005` §4.2（虚拟超级根）、裁定 §4（紧凑索引图）。

## 1. 代码版本

Git `3327fc0`（main）+ Stage 7 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/analysis-memory/src/graph.rs`：从持久层构建**紧凑索引图**（`u32` 节点 + CSR 边 + `u32` shallow size）；GC Root 按 `JPA-04-005` §6.1 十五类分类接入**虚拟超级根**；可达性策略是**入口必填参数**（`ReachabilityPolicy`，软/弱/虚按裁定 §5 证据驱动，不给默认）。纯函数 + 单线程确定序（沿 P4 analysis-cpu 范式）。

## 2. 构建结果

唯一 P5 门禁轮 `docs/reports/evidence/20261203T013941Z/`。本包直接目标：**`jpa_analysis_memory` lib 33 passed**（graph 5 / paths 5 / dominator 5 / hotspot 6 / leak 6 / lib 6）。全库同轮 **1991 passed / 104 目标 / 5 ignored / 0 failed**。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 构建形状 | `empty_build_has_only_super_root`、`node_kind_code_maps_every_object_kind` | 空图只有超级根（不虚构节点）；`ObjectKind` 四态到节点 kind code 全覆盖 |
| 边记账 | `strength_counts_total_matches_edge_count` | 引用强度分桶合计 == 边总数（强/软/弱/虚四桶不重不漏） |
| 策略裁剪 | `policy_excludes_weak_and_phantom_edges` | `ReachabilityPolicy` 按声明裁剪弱/虚边——**不可达与被裁剪的边显式退出而不是静默丢弃**（plan 负例要求） |
| Root 分类 | `is_strong_root_matches_fifteen_kind_table` | §6.1 十五类 Root 的 strong 判定逐类对照表 |
| 预算守卫 | `the_conservative_bound_is_the_smaller_node_count`、`the_analysis_budget_is_strictly_below_the_machine_limit`、`a_zero_or_non_finite_cost_is_refused_rather_than_unbounded` | 预算上界取保守值（节点数/边数较小者）；分析预算严格低于机器上限；零/非有限代价拒绝而非无界 |
| 禁边 | `crate_does_not_reach_the_parser_layer`、`crate_does_not_reach_sibling_analysis_crates`、`the_source_scan_is_not_vacuous` | analysis-memory 不触 parser 层、不私连兄弟 analysis crate（JPA-09-003 §5.3）、源码扫描本身非空转 |

## 4. 测试数据版本

内联测试用 `crates/analysis-memory/tests/common/mod.rs` 的构造图构造器（从 domain 对象组装，**不是理想对象直喂**）；CLI 黑盒侧用 `tests/fixtures/hprof/synthetic/synthetic-h0-id8.hprof`（instances=106 / obj_arrays=18，golden 期望 `tests/golden/memory/synthetic-h0-id8.expected.yaml`）。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`（门禁轮 04 步）。

## 6. 性能数据

**键基数实测基准未落地**（plan Test Plan 的 `resource_budget.rs`（`#[ignore]`，`baseline.sh` 调）断言「峰值随对象数/边数而非文件大小增长」——本轮 `crates/analysis-memory/tests/` 只有 `common/` 构造器，无独立 resource_budget.rs，`scripts/baseline.sh` 亦未接线 ⇒ 清单 **D-90**）。库内的预算**常量守卫**（§3 预算守卫三例）已在，但「峰值随规模增长」的实测曲线与 P4 `analysis-cpu/tests/resource_budget.rs` 同型的断言面没有。

## 7. 已知限制

1. **D-90**：resource_budget 实测基准 + 超预算三态实测 + 并行分片不变性（1/2/4/8 worker）未落地（plan Test Plan 明文要求）。
2. 图构建入口只认「已解析入库的 domain 对象」，不做 HPROF 直读捷径（分层纪律）。
3. CSR 边序按 `(源, 目标)` 键升序固定，重排输入不改变图结构（跨轮可复现），但「插入序敏感」的应用不存在于本包 API。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。判定关键在 §16.3 第 5/6/7 条：空图、策略裁剪、强度记账、Root 分类表四类路径各有显式断言；「不可达不静默丢弃」由策略裁剪用例与 dominator 侧 unreachable 计数（45 = 44 + 虚拟根，⇒ WP-P5-007）双侧钉住。零新增外部依赖，禁边三条（parser 层 / 兄弟 analysis / 空转自检）由内联测试钉住。

## 9. 后续轮补记（2026-12-13 · P10 内存链规模画像）

§6 与 §7 第 1 条记的「`resource_budget.rs` 不存在、`baseline.sh` 未接线 ⇒ **D-90**」本轮**已销**（只销内存链那一份，§7 其余限制不变、历史读数不回改）。三个测量用例均住 `crates/analysis-memory/tests/resource_budget.rs`（同一个 `--test resource_budget` 目标），逐字用例名：

| 欠账 | 用例名 | 读数落点 |
| --- | --- | --- |
| 峰值随对象数/边数增长曲线 | `synthetic_scale_ladder_measured` | `docs/reports/baseline/memory-scale.csv` 中 dataset_id 以 synth- 开头的行 |
| 超预算三态实测 | `budget_verdict_three_states_measured` | 同上；三行均 `verdict=Measured`，note 带 `verdict=Accepted` / `Rejected` / `Degraded`（**新一轮行还带 `tri-state=1` 令牌**，判读件靠它把三态行与阶梯行分开） |
| 并行分片 1/2/4/8 不变性 | `parallel_shard_gain_probe` | 同上，`caliber=synth_probe` 四行带 `workers` 列；`note` 里落 `gain@K`。令牌只存在于修复后的行，读权威轮的 8 行时不得凭本行去对号：`gain-adj@K` / `edge-work-ratio` 与三值 `equivalence=PASS/NODES-ONLY/FAIL` 是修复后代码才写的（**PD-135**），权威轮入仓的 8 行探针里**没有**（**收尾补采轮的 4 行已有**：K=2/4/8 落 `equivalence=NODES-ONLY;blocker=D-406-cross-shard-edges`、K=1 落 `PASS`，且四行均带 `gain-adj@K`/`edge-work-ratio`）——归一值由判读件按 `edges` 列重算，`equivalence=PASS` 在那 8 行里只指「节点集可分区」而边侧 FAIL（**D-406**） |

接线：`scripts/baseline.sh --only mem`（无 bash 环境的等价两条 `cargo test` 命令见 `docs/reports/baseline/README.md` §8）；判读件 `scripts/dev/mem-scale-report.py`；口径与六条不可比声明见同件 §9；判读结论全文（逐 stage 近线性/超线性、CPU/带宽/IO 归因、下一轮单一动作）见 `docs/reports/baseline/P10-内存链规模画像.md`。

两条**与 §1 描述不符的实现期事实**（逐字登在 `JPA-P9-入口门禁判定与合规偏差.md` §24）：

1. **产品入口走的是 `build_compact`，`build` 全仓零产品调用方**——`graph.rs:447-448` 那句「产品路径必须走 build」与现状相反（⇒ **D-403**）。本包 §3 的图构建断言面不受影响，但「哪条入口是产品口径」从此以 `memory_service.rs:148` 为准。
2. **§4 声称的 `tests/common/mod.rs` 构造器此前从未被编译**（无测试目标声明它），本轮接上时修了三处 API 漂移（⇒ **D-405**）。

三态实测还证伪了本包当时的一条预期写法：预算拒绝发生在**节点登记循环内**而非入口预检（`graph.rs:314-320`），所以下一轮写断言时不得用「拒绝后 live 增量完全未上抬」做判据。
