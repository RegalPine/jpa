# WP-P2-007 SQLite 元数据存储 —— 验收证据

依据 `JPA-09-002` §16.2；实现清单 §7 `JPA-WP-P2-007`：Schema / Migration / Transaction / Repository / Index / Backup / Recovery。规范来源 `JPA-07-005` §4–§7、§13、§16、§17、§19；选型依据 ADR-004 / POC-07。

## 1. 代码版本

Git `7b52afaf2f2a5c10a23722e72ef3215b107e679`（main）+ 未提交工作区改动，workspace `0.3.0`。新建 crate `crates/storage`（`sqlite/{connection,migration,repository,transaction,backup,consistency}.rs` + `handle.rs` 不透明句柄）。rusqlite 为**离线可得**依赖（见 `docs/reports/JPA-P0-首轮交付物清单.md` 依赖清单）。

## 2. 构建结果

五步门禁 PASS；`jpa-storage` 单元测试 **199 passed**、集成 **migration 5 + crash_recovery 8 + raw_immutable 7 + columnar_roundtrip 8 = 28 passed**，`clippy --workspace --all-targets --all-features -- -D warnings` 零告警。

## 3. 测试报告（七项清单逐条）

| 清单项 | 实现 | 关键用例 |
| --- | --- | --- |
| Schema | `DOMAIN_TABLES [TableSpec; 43]` ∪ `INFRA_TABLES [TableSpec; 11]` = **54 表**，`COMMON_COLUMNS` 八列前置 | `fresh_database_is_created_at_supported_version_with_every_declared_table`（断言**每一张**声明表都真的建出来，且带 `SUPPORTED_SCHEMA_VERSION = 1`） |
| Migration | 幂等 v0→v1；拒绝降级 | `migrating_an_up_to_date_database_is_a_noop_not_a_rebuild`、`database_from_a_newer_program_is_refused_not_downgraded` |
| Transaction | 单写者 + `BEGIN IMMEDIATE`；`with_transaction` 出错整体回滚 | `put_many_rolls_back_the_whole_batch`（entity_store）、`unit_of_work_is_atomic_and_names_the_offending_row`（wp_p2_010） |
| Repository | 通用 `EntityRow` 读写 + 任务专用 `StorageTaskRepository` | `formal_storage_satisfies_the_p1_repository_contract`（满足 P1 契约回归）、`task_rows_live_in_the_workspace_database`、`unknown_status_labels_are_reported_as_corruption` |
| Index | §17 索引清单 + 索引闸门（唯一性/未确认删除） | `index_admin_gates_unique_and_unconfirmed_drops`；`every_promoted_column_exists_in_the_declared_schema` 保证查询列有列可走 |
| Backup | 在线备份 + 校验 + 恢复前置检查 | `crates/storage/src/sqlite/backup.rs`；`backup_record` 表；`data_is_conserved_across_reopen` |
| Recovery | WAL 断电点注入 + 七项一致性检查 | `crash_while_preparing_rolls_back_and_purges_temp_files`、`published_but_uncommitted_batch_is_completed_after_restart`、`missing_published_file_demotes_the_dataset_and_needs_attention`、`crash_scan_reports_each_of_the_seven_checks`、`orphan_files_are_preserved_and_reported_for_a_human` |

跨切面证据：`second_handle_sees_the_same_schema_and_data`（两个句柄看到同一库，排除「只在内存里成立」）、`batch_state_machine_cannot_be_short_circuited`（批次状态机不可短路）、`replaying_a_crashed_batch_is_idempotent`（重放幂等）。

## 4. 测试数据版本

schema 版本 `SUPPORTED_SCHEMA_VERSION = 1`；v0 夹具为旧版任务库（`legacy_task_database_is_imported_into_the_workspace` 用它做迁移输入）。断电点由测试内显式注入（在 prepare / publish / commit 三个边界处丢弃句柄），不是模拟返回码。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；SQLite 经 rusqlite 静态链接（无系统库版本依赖）。全部用例在 `tempfile::TempDir` 真实文件上运行，重启语义用「重新 `Storage::open`」而非内存复用。

## 6. 性能数据

POC-07 三臂对照（SQLite / 自研列式 / JSONL）×十场景×八指标，100 万行实跑，数据见 `poc/reports/POC-07-实验报告.md` §8/§9；结论入 ADR-004。**口径说明**：报告表格引用基线轮数值，`poc/reports/data/*.json` 是最后一次门禁轮（`20261129T153953Z`）的产物，逐轮数值会随门禁重跑刷新。

## 7. 已知限制

1. **表数与计划不符**：计划 §0 写「实作 40 表」，实际按 `JPA-07-005` §25.2 表清单实作 **54 表**（43 领域 + 11 基础设施），且 `assert_eq!(ALL_TABLES, 54)` 已是单测。登记为偏差 D-2（以规范原文为准）。
2. **单写者并发上限**：写路径串行化，多进程并发写会互相等待；上限未做压测（登记 R-24）。
3. `consistency` 七项检查在 `crash_recovery` 里逐项验证，但**未做**跨工作区全局一致性扫描（多工作区共享磁盘的损坏传播未覆盖）。
4. 备份不含列式文件的原子快照（列式侧由 WP-P2-008 的不可变文件 + manifest 保证）。

## 8. 验收结论

**ACCEPTED**。判定依据：七项清单每项都有具名用例；迁移与恢复走真实文件与真实重开句柄（排除 §16.3「Mock 替代真实格式」）；拒绝降级、孤儿文件保留、缺失发布文件降级数据集等异常路径均有负例；且该存储层被 `data-access`、`query`、`application` 三层真实消费（`formal_storage_satisfies_the_p1_repository_contract` 是跨包契约回归，不是自说自话）。
