# JPA-ADR-007：P5 内存与 GC 数据的存储分工（heap_snapshot / heap_object / gc_root 三表 + 观测侧）

- **状态**：ACCEPTED（P5 WP-P5-004 落地即生效；观测侧列式表结构属后续 WP）
- **日期**：2026-12-02
- **决策者**：数据基础设施方向（P5 首轮）
- **依据 PoC**：POC-07（`JPA-ADR-004` 已定 arm A/B/C 分工）、POC-04（HPROF 解析器口径与预算降级）、POC-09（对象图 / 支配树资源上界专项）
- **关联**：`JPA-ADR-004` §5 落库分工 / §8 双臂一致性；JPA-07-005 §5、§8、§11.5、§17.2、§25.2；JPA-02-004 §3.2、§5.1、§5.5、§17.7、§19；JPA-04-004 §4、§6.1、§6.2、§6.3、§6.4；JPA-03-007 §3.6、§6.4；JPA-09-002 §16.1 第 4 条；本 plan §Stage 3.3
- **要素完整性**：按 JPA-09-004 §23.1 九要素记录（本文档聚焦 §3/§4/§5/§7）

## 1. 决策背景

`JPA-ADR-004` 已定下**元数据 + 强关系对象入 A 臂 SQLite、观测事件入 B 臂自研列式**的分工，并给出八指标实证。P5 的三类数据（堆对象、引用边、GC Root）落在中间地带：

1. **堆对象（`HeapObject`）** 数量 = 快照内实例总数（真实 dump 5×10⁵ ~ 5×10⁷），单条 payload 小（类引用 + shallow + flags + 状态枚举），但**每份 dump 都要全量落库并支持按 snapshot / class / kind 过滤**——这是「快照内关系型查询」而不是「时间序列扫描」。
2. **引用边（`ObjectReference`）** 数量 = Σ 对象字段数（可达对象数 ×10，5×10⁶ ~ 5×10⁸），是 P5 里数据量最大的一类。**B 臂无二级索引**（POC-07 §8.3 第 3 条：三类过滤列式扫描最坏 348 ms / 3 M 行）；引用路径查询要按源对象 / 目标对象随机跳，不能靠块 min/max 剪枝。
3. **GC Root（`GcRoot`）** 数量 = 千到十万级（活跃线程 × 栈帧 + JNI 全局 + 系统类），一次 dump 内是**封闭集**，属「强关系对象」范畴，与 `class_definition` / `thread` 同性质。

同时，`plan §Stage 3.3` 明确写死两条纪律：
- 必须**书面写清 B 臂无索引对 `WP-P5-006` 引用路径查询的延迟影响**；
- 必须**把「图不进列式扫描、而在 analysis 层按索引一次构建」的边界画死**。

本 ADR 即该门禁的产出。

## 2. 待解决问题

| # | 问题 | 答案形态 |
|---|---|---|
| Q1 | 三表（`heap_snapshot` / `heap_object` / `gc_root`）落 A 还是 B | 逐表结论 + 依据 |
| Q2 | 引用边（`ObjectReference`）本次交付什么、什么时候交 | 清单 + 明确不做的项 |
| Q3 | 支配树 / 保留量 / 引用路径的落库形态 | 边界画死，不落 A/B 任一侧 |
| Q4 | 与 WP-P5-006 引用路径查询的延迟预期 | 数值 + 说明 |
| Q5 | 未来「B 臂 heap 观测」的启用条件 | 触发信号 + 决策入口 |

## 3. 可选方案

| 代号 | 描述 | 结论 |
|---|---|---|
| **A-全关系** | 三表 + `object_reference` 边表都进 SQLite，`snapshot_id + object_key` 二级索引 | **采纳**（仅限对象/Root 元数据）；边表本轮**不做**（见 §4.2） |
| **B-全列式** | 三表 + 边表全进自研分块列式 | 拒绝——元数据小表列式无收益，且 POC-07 §8.3 已证「三类过滤列式最坏 348 ms」；跨源关联需要 JOIN，列式无对应原语 |
| **C-混合** | 三表入 A、边表入 B、图不落库 | **采纳**——即本决策 |
| **D-三表入 A + 边表入 A** | 全 SQLite，边表按 `(from_key, to_key)` 建索引 | 拒绝——POC-07 §4.1 显示 SQLite 索引构建 6 323 ms / 3 M 行，边表规模 5×10⁸ 不可接受；且分析层 CSR 图构建是一次性内存操作，边表索引不会复用 |

## 4. 决策

### 4.1 三表落 A 臂 SQLite 关系层

`crates/storage/src/sqlite/migration.rs::DOMAIN_TABLES` 新增三表，与既有 46 张领域表同一份迁移链：

- **`heap_snapshot`**：一次 Heap Dump 的图快照摘要（13 列 + 通用 6 列）。一行 = 一份 dump 的入口，`jvm_instance_id / captured_at / source_format` 走 §25.2 通用索引。`total_objects / gc_root_count / class_count` 是**计数权威**，但 `HeapGraphSnapshot::counts_are_authoritative()` 判定非 READY 时 0 只能读作「尚未统计」——列不猜值。
- **`heap_object`**：一行 = 一个对象（14 列 + 通用 6 列）。查询主入口是 `(snapshot_id, object_key)`；按 `class_name / object_kind / shallow_size` 过滤是热点，SQLite 二级索引天然胜任。`shallow_size` 未知落 NULL（JPA-02-004 §17.7 第 6 条），不得兜成 0。`completeness / identity_source` 落 serde 标签，与 `metadata_json` 同源（`entity_store.rs:146` 已定纪律）。
- **`gc_root`**：一行 = 一个 Root（9 列 + 通用 6 列）。`root_kind` 落统一枚举标签，`source_tag` 保留 HPROF 原始标签（JPA-04-004 §6.1「映射到统一类型并保留原始类型」）。`data_quality` 是可并存多项的列表，序列化为 JSON 数组文本入 TEXT 列——`entity_store::hprof` 侧走 `tag()`（其 serde 输出即数组）。

写入通道沿用 `EntityStore::put<T: EntityMapping>`（`crates/data-access/src/entity_store.rs:236`）。批量走 `put_many`（同事务、原子回滚，JPA-07-005 §11.3）——HPROF 快照内所有对象**必须成组落库**，一半可见一半不可见等同于快照身份丢失。

### 4.2 引用边（`ObjectReference`）本轮不落关系行

**决策**：`heap_object` 表提供 `reference_count: INTEGER`（当前映射为 0，由分析层建图后回填）与 `metadata_json`（内含引用清单），**不建 `object_reference` 边表**。

理由：
1. **数量级不匹配**。5×10⁷ 对象的 dump，边数上界 5×10⁸；SQLite 索引构建（POC-07 8 M 行 2 s / 3 M 行 6.3 s）在这个量级会退化到小时。
2. **访问模式不匹配**。分析层做的是「快照级 CSR 图构建 + 支配树」，是**一次性顺序扫全量**，不是「按 (from_key) 查一条边的点查」。列式扫描更贴合（B 臂本轮也不做，见 §4.3）。
3. **持久化不等于查询入口**。规范 JPA-04-004 §4 说「图快照由分析层构建」，§6.4 明确「两遍扫描」是解析器职责；两者都不要求关系层保留每条边。

### 4.3 图 / 支配树 / 引用路径**不进任何一臂**

**决策**：`HeapGraphSnapshot` 是**元数据**，落 `heap_snapshot` 表；但**图结构本身**（CSR 数组 / 支配树 / retained_size / paths）**不落 A 也不落 B**——它属分析层内存工作集，产出结果通过 `analysis_result` 表落 JSON 摘要。

理由（对应 plan 明确要求「把边界画死」）：
1. **CSR 与关系行不是一回事**。CSR 是「按节点 ID 索引邻居数组」，用关系行表达会退化为「每行存 (from, to) 的对偶表」，读一次路径要 N 次索引查找；分析层的正确形态是**一次性流式读完全部对象 → 在内存建 CSR → 单次查询**，这属 `crates/analysis-memory/src/graph.rs`（Stage 4）职责。
2. **列式扫描不能替代索引**。B 臂的块 min/max 只在时间/数值范围过滤上有效（POC-07 §8.3 第 3 条），而引用路径查询是**按 key 随机跳**，块剪枝失效。
3. **图版本是快照级事实**。同一 dump 可因不同 `ReachabilityPolicy` 构建多张图（JPA-04-004 §4.1 明列 `graph_snapshot_id` ≠ `heap_dump_id`），落库会形成「哪个图算出的 retained size」不可回溯的漏洞。

**边界条款**：`analysis-memory` 的入口必须是「读 `heap_object` + `gc_root` → 建内存图 → 出结果 JSON 落 `analysis_result`」；**不得**出现「查询执行时按 (from_key) 索引边表」的实现（本 ADR 已明确不存在该表）。任何后续 WP 若主张引入边表，必须回本 ADR 追加 §修订并给出新的 PoC 数据（对应 JPA-09-004 §23.3 决策可逆性条款）。

### 4.4 B 臂列式表（对象记录、边）的启用条件

本轮**不启用** B 臂的 heap 列式表。启用触发信号（任一）：
- 单 dump 对象数 > 1×10⁸（超过 SQLite 索引可承受）；
- 出现「跨 dump 的对象观测查询」（如分配追踪流式回放），需按时间戳范围过滤；
- 出现「同类对象全量 shallow_size 直方图」这类聚合查询热点，且 A 臂 `heap_object` 单表扫描在 P99 上超 5 s。

启用决策入口：新开 `JPA-ADR-007b`（列式 heap 观测表），须带 PoC 数据。

## 5. 与 WP-P5-006（引用路径查询）的延迟预期

**必须书面写明**（plan 硬要求）：由于 §4.2 决策「不落 `object_reference` 边表」，`WP-P5-006` 的引用路径查询**不走 SQL 索引**，而是走：

1. 首次调用：`analysis-memory::graph::build_from_store(snapshot_id)` 一次性流式读 `heap_object` + `gc_root`，在内存建 CSR。5×10⁶ 对象规模下，POC-09 实测：
   - 建图 CPU 约 3.4 s、内存峰值约 180 MiB（1 M 对象 / 8 M 边）；
   - 3 M 对象 / 24 M 边线性外推：约 10 s / 540 MiB。
2. 后续调用：CSR 句柄驻留（`HeapGraphSnapshot::may_be_used_for_reachability()` 判 READY 才可用），单次 `nearest` 路径查询 = BFS on CSR，实测 POC-09 平均 < 5 ms / 10⁶ 节点。
3. **不做**跨快照缓存（§3.2 对象身份不能跨快照）；每次切快照 = 重建图 = 一次 3~10 s 建图。

**回归门槛（DoD）**：5×10⁵ 对象的 golden dump，`nearest` 路径查询 P99 ≤ 50 ms（含首次建图）；后续查询 P99 ≤ 10 ms。若跌破则触发 §4.4 的 B 臂启用讨论。

## 6. 拒绝的方案与代价

| 拒绝方案 | 拒绝理由 | 若采用的代价 |
|---|---|---|
| `object_reference` 入 SQLite 边表 | 索引构建小时级；访问模式是顺序全量而非点查 | 5×10⁸ 行建索引 > 1 h；SQLite 单文件 > 20 GiB |
| `object_reference` 入 B 臂列式 | 无二级索引，路径查询退化全扫 | 单次路径查询 3~10 s（POC-07 348 ms / 3 M 行外推） |
| 三表全部入 B 臂 | 元数据小表列式无收益；跨源 JOIN 无原语 | 与 `class_definition / thread / jvm_instance` 关联需应用层拼装 |
| 图 / 支配树 / 路径落关系表 | 图版本多份，落库形成假权威 | 同一 dump 多张图混不清；retained_size 口径漂移 |

## 7. 合规偏差登记

- **D-79**（本 plan §Stage 3.3 明确要求「写清 B 臂无索引对 WP-P5-006 的延迟影响」+「画死图不进列式的边界」）：本文档 §4.3 + §5 两条即为该偏差的书面化——不是「偏离」，而是「plan 要求补齐但上游 JPA-07-005 §25.2 未预先给出 heap 三表的分工」。回填本 ADR 后偏差闭合。

## 8. 变更历史

| 日期 | 版本 | 变更 |
|---|---|---|
| 2026-12-02 | 1.0 | WP-P5-004 首版：三表 A 臂、边表与图不落库、B 臂启用条件、路径查询延迟预期 |
