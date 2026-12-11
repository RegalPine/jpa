# WP-P5-002 HPROF 对象记录解析 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §10 `JPA-WP-P5-002`（Class、Instance、Array 和 Root 记录）为准。规范来源 `JPA-03-007` §3.4（Record 遍历六项要求）、§3.5（heap 子记录）。

## 1. 代码版本

Git `3327fc0`（main）+ Stage 7 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/parser-hprof/src/records.rs`（顶层记录遍历：识别 tag / 校验 length / 限制读取范围 / 校验 payload / 记录未知记录 / 不支持即产明确错误或降级状态）与 `heap_records.rs`（§3.5 heap 子记录逐个建模，未支持的显式声明未支持，HotSpot 扩展走独立模块并保留原始记录位置）。

## 2. 构建结果

唯一 P5 门禁轮 `docs/reports/evidence/20261203T013941Z/`。本包直接目标：**`jpa_parser_hprof` lib 22 passed**（与 WP-P5-001/003 共目标）+ `tests/real_dump.rs` 6 passed。全库同轮 **1991 passed / 104 目标 / 5 ignored / 0 failed**。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 规范钉面 | `type_code_tables_are_pinned_to_the_hprof_spec`、`section_3_4_requires_are_each_pinned` | 基本类型 code 表与 §3.4 六项要求逐条钉住（校验缺一项即测试红） |
| 根记录 | `root_tail_is_the_observed_layout_row_by_row`、`gd_p10_at_least_one_of_every_common_root_kind_appears` | 根尾部按观测布局逐行建模；真实 dump 上七类常见 Root 至少各出现一次 |
| 两遍扫描 | `field_layout_needs_the_second_pass_when_class_follows_instance` | 类信息后置时 field layout 补解析（第二遍），实例字段不丢 |
| 未支持显式化 | `unsupported_hotspot_private_subrecord_aborts_only_the_segment` | HotSpot 私有子记录显式未支持，只中止当前堆段、**不 desync 下一条顶层记录**（`a_broken_segment_does_not_desync_the_next_top_level_record` 双保险） |
| 引用记账 | `reference_integrity_problems_are_counted_per_class_and_degrade`、`gd_p10_reference_edge_counts_are_two_track` | 引用完整性问题按类计数并降级（不用 `Ok` 掩盖）；真实 dump 的边计数双轨可对账 |

## 4. 测试数据版本

与 WP-P5-001 同一夹具集：`tests/fixtures/hprof/synthetic/`（正例 id4/id8 + **malformed-* 十项负例**，其中 `malformed-unknown-record.hprof` / `malformed-unknown-subrecord.hprof` / `malformed-duplicate-records.hprof` 直接打本包的未知记录与重复记录路径）+ GD-P10 真实双臂。**Mock/合成数据的角色（§16.3）**：解析输入全部是磁盘字节。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`（门禁轮 04 步）。

## 6. 性能数据

同轮日志：`jpa_parser_hprof` lib 22 用例合计 **0.00 s**。子记录循环的规模化行为由 POC-04-scale h2/h3/h4（POC-04-console.txt 的 1×/4×/16× 档）与门禁轮 `23-poc-04` / `24-poc-09` 两步实跑承担。

## 7. 已知限制

1. **§3.5 二十类 heap 子记录中，HotSpot 私有扩展显式未支持**：`unsupported_hotspot_private_subrecord_aborts_only_the_segment` 证明的是「显式声明 + 段内中止 + 顶层同步恢复」，不是「已解析」——伪装成已解析是被禁的（P4 D-71 同口径）。
2. 引用完整性降级只覆盖「引用指向不存在对象」一类；跨 dump 的对象同一性判定**不做**（`ObjectIdentity` 快照上下文纪律，⇒ WP-P5-004）。
3. root_tail 的逐行布局以 OpenJDK 21 / 8 观测为准，其他 JVM 实现的 Root 变体（如 JRockit 遗留格式）无夹具（⇒ D-89 族）。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。判定关键在 §16.3 第 5/6/7 条：未知记录、未知子记录、损坏段、截断段、引用完整性问题五类异常路径全部「可见 / 被拒 / 记账」且不 desync；§3.4 六项要求逐条有钉面用例。零新增外部依赖，禁边由架构守护守住。
