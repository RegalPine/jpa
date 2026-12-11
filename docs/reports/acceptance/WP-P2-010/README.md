# WP-P2-010 数据集生命周期 —— 验收证据

依据 `JPA-09-002` §16.2；实现清单 §7 `JPA-WP-P2-010`：Dataset、Dataset Version、Import Session、Parsing Session、Retention、Cleanup、Recovery。规范来源 `JPA-07-005` §13（数据集与版本管理，13.2 七态）、§11（写入架构：11.4 幂等写入 / 11.5 跨存储一致性 / 11.6 Manifest）、§15（数据生命周期管理：15.1 阶段 / 15.2 策略 / 15.3 清理 / 15.4 软删与物理删）、§14（缓存架构）、§16（备份与恢复）；`JPA-02-012` §22。

## 1. 代码版本

Git `7b52afaf2f2a5c10a23722e72ef3215b107e679`（main）+ 未提交工作区改动，workspace `0.3.0`。实现位于 `crates/storage/src/{dataset.rs, lifecycle/{retention,cleanup,archive,recovery}.rs, cache/, index/}`（后两者是目录 + mod.rs，与计划 §8 原文写法一致，不是单文件） + `crates/data-access/src/{import_pipeline.rs, lifecycle_service.rs, columnar_export.rs}`；集成证据 `crates/data-access/tests/wp_p2_010.rs` 与 `crates/storage/tests/crash_recovery.rs`（后者是真实重开句柄的断电点用例，本轮从 8 个增至 **9** 个）。

## 2. 构建结果

`tests/wp_p2_010.rs` **11 passed**、`tests/crash_recovery.rs` **9 passed**、`tests/columnar_export.rs` **9 passed**（归档即转列式路径）；生命周期相关单元测试 `dataset 8 + retention 8 + cleanup 9 + archive 4 + recovery 6 + cache 7 + index 4 = 46 passed`；主 workspace 全库 **1 140 passed / 0 failed**（增补门禁轮 `docs/reports/evidence/20261130T010659Z/04-test.log`，本文上一版写的 1 123 属旧轮数字）；§24.2 溯源字段补全使全库达 **1 143 passed**（`docs/reports/evidence/POST-DOCS-VERIFY.txt` §8，+3 全部在 domain 侧），WP-P2-011 的部分交付修复再 +1 ⇒ 最终交付态 **1 144 passed**（同文件 §9）；两次增量都不涉及本 WP，用例数未变。上一版对 46 的拆分把 `dataset` 写成 9、`cleanup` 写成 8，实际按代码与日志是 **8 / 9**（总数不变）。

## 3. 测试报告（七项清单逐条）

| 清单项 | 实现 | 关键用例 |
| --- | --- | --- |
| Dataset | 七态状态机（§13.2：`Created` / `Ingesting` / `Ready` / `Partial`（有已知缺口）/ `Corrupted` / `Archived` / `Deleted`），非法迁移拒绝、`Deleted` 为默认态 | `dataset_state_machine_walks_the_seven_states`（**逐条迁移表**，不是只测好路径）、`deleted_is_terminal`、`illegal_transitions_are_rejected`、`corrupted_dataset_is_not_queryable_but_recoverable`、`mark_ingested_drives_state_by_explicit_completeness`（完整性由调用方**显式声明**，不由行数猜测）、`integrity_from_manifest_catches_count_mismatch` |
| Dataset Version | 版本不可覆盖，快照冻结版本并检测漂移 | `versions_are_not_overwritten_and_snapshots_detect_drift`、`snapshot_freezes_version_and_detects_drift`、`manifests_are_bound_to_one_dataset_version` |
| Import Session | 导入会话按内容指纹去重，落 `import_session` + 来源登记 + 定位 | `sessions_dedupe_by_fingerprint_and_locations_roundtrip`、`an_import_lands_asset_source_task_records_and_locations`、`reimporting_the_same_content_reuses_the_asset_and_appends_rows` |
| Parsing Session | 每次导入产生一个解析任务并携带识别出的格式与载体 | `a_dataset_gains_a_source_and_a_parse_task_per_import`、`the_pipeline_reports_the_recognised_format_and_carrier_kind`、**`an_unrecognisable_file_fails_without_leaving_a_running_parse_task`**（失败不留「永远在跑」的僵尸会话） |
| Retention | 策略表（§15.2）+ 阶段表（§15.1）全部按规范行枚举，边界与「不可归一化时钟」单列 | `policy_table_covers_every_spec_row`、`stage_table_maps_to_six_spec_stages`、`dataset_type_maps_to_policy_row`、`file_name_maps_to_policy_row`、`expiry_boundary_keeps_the_last_full_day`、`rebuildable_and_sole_copy_rows_are_distinguished`（**唯一副本永不按「可重建」删**）、`retain_all_never_expires_and_deleted_datasets_are_skipped`、**`unnormalizable_clock_is_indeterminate_not_expired`**（时间戳无法归一化时判 indeterminate，不得当作已过期删除） |
| Cleanup | 软删默认、硬删两道闸门、归档带 sidecar 清单且可回读校验 | `delete_is_soft_by_default_and_purge_passes_two_gates`、`references_block_hard_delete_with_reasons`（**被引用即拒并给理由**）、`hard_delete_invalidates_cache_and_records_audit`、`hard_delete_removes_consistency_history`、`preview_reports_expired_blocked_and_disk_items`（先预览再动手）、`soft_delete_keeps_files_and_rows_then_hard_delete_removes_both`、`purge_expired_soft_deletes_this_round_and_hard_deletes_previous`（两轮制，无「一次调用直接物理删」）、`archive_keeps_files_and_writes_sidecar_manifest`、`archive_refuses_ineligible_state_and_missing_files_without_side_effects`、`sidecar_round_trips_and_records_archive_time`、`verify_detects_deleted_and_truncated_archive_files`、`rewriting_the_same_version_never_clobbers_the_first_evidence`、`archive_then_restore_returns_the_dataset_to_service`（归档可回，回后重新可查）、**`archive_to_columnar_lands_parts_and_writes_the_sidecar`**（ADR-004 N3：归档同时落列式副本 + 旁挂清单） |
| Recovery | 崩溃点分类 + 提交点前后语义不同 + 孤儿保留 + **完整性判定不被补提交抹掉** | `published_but_uncommitted_window_is_recoverable`、`committed_batch_replays_and_duplicate_record_is_skipped`（幂等重放）、`crash_mid_commit_is_completed_not_rolled_back`、`preparing_batch_is_rolled_back_and_temp_is_purged`（单元侧）+ `crash_while_preparing_rolls_back_and_purges_temp_files`（真实重开句柄侧）、`missing_files_downgrade_dataset_and_orphans_are_preserved`、`incomplete_indexes_are_rebuilt_and_state_machine_is_not_bypassed`（**补索引不得绕过状态机**）、`action_classification_holds_the_hard_constraint`、`clean_workspace_needs_no_action`、`a_healthy_workspace_needs_no_recovery`、`orphan_files_are_preserved_and_reported_for_a_human`、`replaying_a_crashed_batch_is_idempotent`、`batch_state_machine_cannot_be_short_circuited`、`crash_scan_reports_each_of_the_seven_checks`（§17.1 八项逐条报）、**`completing_a_commit_does_not_upgrade_a_partial_dataset`**（本轮新增：补提交只能补写「没来得及落库的提交」，不得把 `PARTIAL` 抬成 `READY`；`record_count` 按清单更新可以，动完整性声明不行） |

分页与事务（生命周期依赖的读写底座）：`keyset_and_streaming_never_reread_or_drop_rows`（KEYSET/流式不重读不丢行）、`offset_pages_jump_and_report_truncation`（OFFSET 跳页并如实报截断）、`unit_of_work_is_atomic_and_names_the_offending_row`（出错整体回滚并点名坏行）、`index_admin_gates_unique_and_unconfirmed_drops`（索引名未声明拒绝建、删除需二次确认）、`undeclared_index_name_is_refused`、`dropped_index_is_reported_missing_and_can_be_rebuilt`。缓存：`keys_carry_dataset_version`（**键含版本，换版本不会读到旧数据**）、`dataset_invalidation_only_touches_that_dataset`、`oversized_entry_is_refused_not_cached`、`large_object_entry_cap_protects_other_caches`、`budget_evicts_least_recently_used`、`hit_and_miss_are_counted`、`invalidation_reports_whether_an_entry_was_actually_dropped`。

## 4. 测试数据版本

事件行夹具 500 ~ 2 000 行；保留策略表版本 = `JPA-07-005` §15.2 原表行数（`policy_table_covers_every_spec_row` 断言覆盖每一行）；阶段数固定六（`stage_table_maps_to_six_spec_stages` 对应 §15.1）；归档 sidecar 与列式 `FORMAT_VERSION = 1` 同批。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-storage -p jpa-data-access --all-features`。恢复用例的「重启」是**丢弃句柄后重新 `Storage::open`**（`crates/storage/tests/crash_recovery.rs` 全部走 `TempDir` 真实工作区），磁盘占用类检查在真实目录上跑（`in_memory_workspace_skips_disk_checks_but_still_expires` 专门证明内存态会跳过磁盘检查这一差异，避免两条路径混淆结论）。

## 6. 性能数据

未做基准。清理预览（`preview_reports_expired_blocked_and_disk_items`）会先给出「本次可释放字节 / 被阻塞条目」，磁盘余量来自 WP-P1-007 的真实 `statvfs`；批量删除的分批大小未压测（与 R-24 单写者上限同批评估）。

## 7. 已知限制

1. **两阶段硬删除依赖「轮次」而非时间窗**：本轮实现是「上一轮已软删 → 本轮硬删」，若上层只调用一次 `purge`，物理空间不会回收；UI/CLI 必须把「第一次删只是标记」讲清楚。
2. 归档**不做异地/对象存储**，只在同卷移动文件并写 sidecar 清单，因此磁盘整体损坏时归档与主数据同归于尽（登记 R-27 的容量场景）。
3. `Recovery` 的动作分类是保守策略（宁可报「需人工」也不自动删孤儿：`orphan_files_are_preserved_and_reported_for_a_human`），代价是损坏工作区可能长期占盘。
4. Import/Parsing Session 的会话记录落在同一库，**未做会话级并发上限**（并发导入的会话数受 WP-P1-007 任务准入约束，不由本层保证）。
5. **`archive()` 本身不转列式**：ADR-004 N3 的「归档即转列式」走 `LifecycleService::archive_to_columnar`，它是一个单独的方法而不是默认归档行为——因为归档可能是「只为了从可查面移出」而不希望多花一次全量重排。上层选哪个入口决定了盘上有没有列式副本，本报告不对此做自动判定（属 P4 形态层的策略）。
6. **顺序硬约束**：`archive_to_columnar` 必须先导出再归档（导出对 `ARCHIVED`/`DELETED` 直接拒绝），否则必然失败；这是设计而非缺陷（归档后的数据不该被后台动作静默复活），但产品入口接入时极易写反，已写进 `lifecycle_service.rs` 的方法文档并由 `archive_refuses_ineligible_state_and_missing_files_without_side_effects` 间接守位。

## 8. 验收结论

**ACCEPTED**。七项清单逐项有具名用例，且三条最容易被「简化掉」的安全语义都有反向断言：唯一副本不按可重建删除、时钟不可归一化时判 indeterminate 而非过期、被引用时拒绝硬删并给理由。状态机测试是**全迁移表遍历**（含非法迁移），满足 §16.3「不得只验证正常路径」；恢复语义走真实重开句柄而非内存复用。本轮额外关闭 D-10（归档路径接下列式写侧）并补上「**补提交不得抬升完整性**」这条回归，因此生命周期与列式存储不再是两条不相交的线。
