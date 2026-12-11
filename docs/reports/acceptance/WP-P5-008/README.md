# WP-P5-008 内存热点分析 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §10 `JPA-WP-P5-008`（类直方图、实例数量和对象保留量分析）为准。规范来源 `JPA-04-005` §3、裁定 §2 第 ③ 臂（`jcmd GC.class_histogram` 活体对照）。

## 1. 代码版本

Git `3327fc0`（main）+ Stage 7 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/analysis-memory/src/hotspot.rs`：类直方图 / 实例数 / Shallow 合计 / 大对象 / 大集合 / ClassLoader 保留量，Top-N 用**固定堆（全排序）**证法（复用 P4 `analysis-cpu/src/hotspot.rs` 的「固定堆 == 全排序」等价证明）。

## 2. 构建结果

唯一 P5 门禁轮 `docs/reports/evidence/20261203T013941Z/`。本包直接目标：**`jpa_analysis_memory` lib 33 passed**（hotspot 6 例在内）+ CLI 黑盒 `memory_gc.rs` 的 `--top` 断言。全库同轮 **1991 passed / 104 目标 / 5 ignored / 0 failed**。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 直方图 | `histogram_groups_by_class_idx`、`top_classes_matches_full_sort_when_n_ge_len` | 按类索引分组；`n ≥ len` 时 Top-N 与全排序完全一致（固定堆证法的等价性锚点） |
| 阈值边界 | `big_objects_respects_threshold_inclusive` | 大对象阈值**含等于**（闭区间语义钉住） |
| 集合识别 | `big_collections_only_arrays` | 大集合只认数组型（不把普通实例冒充集合） |
| Loader 保留量 | `classloader_counts_dominated_class_objects`、`strength_label_covers_all_seven_variants` | ClassLoader 保留量按支配树上的类对象计数；强度标签覆盖全部七变体（不出现未映射标签） |
| CLI 出口 | `crates/app-cli/tests/memory_gc.rs::memory_analyze_parses_the_synthetic_dump_and_carries_the_summary` | `--top 5` 生效（`assert!((1..=5).contains(&top))`），真实行数由 dump 类分组数决定且注释写明合成件只有 2 个可分组类 |
| 活体对照 | 门禁轮 `24-poc-09` 三臂第 ③ 臂 | `jcmd GC.class_histogram` 活体输出与库计算同源对账（裁定 §2 第 ③ 臂） |

## 4. 测试数据版本

构造图（common/mod.rs）+ `tests/fixtures/hprof/synthetic/synthetic-h0-id8.hprof`（golden 期望 `synthetic-h0-id8.expected.yaml`）+ GD-P10 真实双臂的 class-histogram 采集件（`GD-P10-jdk21-macos-aarch64-small/` 下 `class-histogram-jdk21.txt` / `class-histogram-jdk8.txt`）。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`（门禁轮 04 步）；活体对照臂用本机 JDK 21 的 `jcmd`（Stage 0 采集件，非本轮新采）。

## 6. 性能数据

Top-N 固定堆的等价性有证明（`top_classes_matches_full_sort_when_n_ge_len`），但直方图在 GD-P10 中/大档的规模化时延无独立实测（同 **D-90**）。活体对照的时延数字属 Stage 0 采集记录，不外推为产品吞吐。

## 7. 已知限制

1. **Class Loader 保留量只计支配树上的类对象**：JNI 全局引用等旁路持有不计（§7 与 `JPA-04-005` §2.5 口径一致）。
2. 活体 `jcmd GC.class_histogram` 只在 GD-P10 采集时跑过一次（Stage 0），本轮未重新采集——活体对照的证据是**固定采集件**而非实时复核（⇒ D-89 族）。
3. 大集合阈值无 CLI 旋钮暴露（库内常量），调整需改代码（无配置化需求登记，属后续轮）。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。判定关键在 §16.3 第 5/6/7 条：分组、等价排序、闭区间阈值、数组限定、七变体标签五类断言各有独立用例；`--top` 的生效区间有黑盒断言；活体对照以固定采集件参与三臂判定表（`24-poc-09`）。零新增外部依赖。
