# WP-P5-004 对象存储模型 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §10 `JPA-WP-P5-004`（对象身份、对象类型和对象引用模型）为准。规范来源 `JPA-02-004` §4~§7、`JPA-04-004` §4、`JPA-04-005` §2.1~§2.7（纯定义）。

## 1. 代码版本

Git `3327fc0`（main）+ Stage 7 未提交工作区改动，workspace `0.5.0`。三处承载：(a) `crates/domain/src/memory.rs`（`Heap`/`MemorySpace` **只建堆内子集**、`HeapObject` 含 `ObjectKind` 四态、**`ObjectIdentity` 必带快照上下文**、`ObjectField`/`ObjectReference`、`GCRoot` 七类 + ROOT_UNKNOWN 拒绝、`HeapGraphSnapshot`、`SizeAccounting` 口径枚举、`ReachabilityPolicy` 相容矩阵——**只建模型与契约，无启发式**，domain 硬约束 1）；(b) `crates/data-access/src/entity_store/hprof.rs`（`ParsedRecord → domain::memory::*` 映射落库）；(c) 存储选型裁定 `docs/adr/JPA-ADR-007`（A 臂 SQLite 元数据 + B 臂自研分块列式观测，POC-07 §8.3 三条事实分工）。

## 2. 构建结果

唯一 P5 门禁轮 `docs/reports/evidence/20261203T013941Z/`。本包直接目标：**`jpa_domain` lib 232 passed**（P4 195 → +37，其中 memory.rs 18 / gc.rs 19）+ **`jpa_data_access` lib 55**（+2）+ `entity_store.rs` 集成 **17 → 20**（+3 全部 `wp_p5_004_*`）。全库同轮 **1991 passed / 104 目标 / 5 ignored / 0 failed**。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 落库往返 | `wp_p5_004_heap_object_roundtrip_through_sqlite`、`wp_p5_004_gc_root_roundtrip_and_root_kind_mapping`、`wp_p5_004_heap_graph_snapshot_roundtrip_and_time_null_safety` | 对象 / 根 / 快照三型经 SQLite 往返无损；root kind 映射走 entity_store 既有表；快照时间可空安全 |
| 结构守卫 | `crates/domain/src/memory.rs` 18 例（枚举基数 + 不变量 + serde 往返；`enum_cardinality` 与 `serde_contract` 同步登记 `ALL` 与 `schema_version`） | `ShallowSize` 非负且带口径、`RetainedSize <= 可达集总 Shallow`、`ObjectKind` 与 array 长度一致、`GCRoot` 未识别值不静默转零、`ObjectIdentity` 跨快照不等价的显式否决入口唯一 |
| 映射门 | `crates/application/src/memory_service.rs::map_root_kind_matches_the_entity_store_table` | application 层映射与 entity_store 表逐行一致（单一真相） |
| 差分契约 | 复用 `profile.rs:1865` 的 `ComparabilityVerdict` + `ComparisonDimension`，加性扩枚举并登记基数，**不新建第二个 verdict 类型** | 计划「5.0 §12 verdict 与 P5 内存差分共用同一口径」落地 |

## 4. 测试数据版本

`tests/fixtures/hprof/synthetic/synthetic-h0-id8.hprof`（12 014 B / sha256 `6b3714cf72e60d2d`）为解析入口；GD-P10 真实双臂供 parse 层计数对账。**Mock/合成数据的角色（§16.3）**：落库往返用例的 domain 对象由 `hprof_heap_object()` 等**构造器从解析产物映射而来**（entity_store.rs :1438 起），不是凭空 new 的理想对象。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`（门禁轮 04 步）。真实 SQLite（`entity_store.rs` 集成目标）。

## 6. 性能数据

存储选型的量化依据在 POC-07 §8.3（A 臂建索引 vs 列式提交点 41 倍差；B 臂三类过滤无二级索引），POC-07 数据经门禁轮 `12-poc-07` 步实跑复核。**B 臂（数据集列式回读）本轮未实装**（⇒ **D-87**，R-54）：`jpa memory analyze` 只有 `--file` 入口。

## 7. 已知限制

1. **堆内子集**：Metaspace / Code Cache / Thread Stack / Direct / Native 不在本轮 `MemorySpace`（逐行写清交付边界，P4 O2 纪律）。
2. **B 臂回读未实装**（⇒ **D-87**）：已导入数据集的内存分析回读通道属下一轮。
3. `ObjectIdentity` 只保证「跨快照不判同」，不提供「跨快照判同」的证据通道（`is_same_object_across_snapshots()` 类入口是显式否决）。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。判定关键在 §16.3 第 5/6/7 条：domain 18 例结构守卫逐条钉住不变量，落库往返三型真实 SQLite 验证，枚举基数与 serde 契约同步登记；差分契约复用不重建（无第二 verdict 类型可 grep 证明）。架构守护 `the_internal_dependency_graph_is_acyclic` 同轮守住 domain 不得依赖分析层的方向。
