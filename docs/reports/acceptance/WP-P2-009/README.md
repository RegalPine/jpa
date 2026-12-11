# WP-P2-009 列式存储实现 —— 验收证据

依据 `JPA-09-002` §16.2；实现清单 §7 `JPA-WP-P2-009`：「按 PoC 结论实现列式方案」。规范来源 `JPA-07-005` §7（Arrow/Parquet 定位与 7.4/7.5 Schema 演进）、§8（Parquet 文件组织：8.1 目录结构 / 8.3 Row Group / 8.4 压缩 / 8.5 小文件合并，本实现按该语义落自有格式）、§11.5（跨存储一致性）/§11.6（Manifest）、§12.3（谓词下推）；决策依据 `JPA-ADR-004` D1/D3、POC-07 报告。

## 1. 代码版本

Git `7b52afaf2f2a5c10a23722e72ef3215b107e679`（main）+ 未提交工作区改动，workspace `0.3.0`。格式实现在 `crates/storage/src/columnar/{mod,schema,writer,reader,compaction}.rs`（自研格式 `JCOL` v1），后端抽象在 `crates/storage/src/traits.rs::ColumnarStore`，读侧接入位在 `crates/data-format/src/registry.rs`，**写侧调用方在上一层**：`crates/data-access/src/columnar_export.rs`（`ColumnarExporter`）与 `crates/data-access/src/lifecycle_service.rs::archive_to_columnar`。证据取自门禁轮 `docs/reports/evidence/20261130T010659Z/04-test.log`（该轮后无代码改动，只有文档回填）。

## 2. 构建结果

`jpa-storage` 侧：`columnar` 模块单元测试 **30 passed**（`compaction` 7 / `reader` 10 / `schema` 7 / `columnar::tests` 6）、`tests/columnar_roundtrip.rs` **8 passed**、`tests/crash_recovery.rs` **9 passed**、lib 合计 **199 passed**。`jpa-data-format` 侧：`columnar` 模块单测 **10 passed** + `tests/columnar_backend.rs` **8 passed**。`jpa-data-access` 侧：`tests/columnar_export.rs` **9 passed**。`jpa-application` 侧：`tests/import_e2e.rs` **8 passed**。`clippy --workspace --all-targets --all-features -- -D warnings` 零告警。

**口径说明**：`writer.rs` **没有模块内单测**（`grep -n 'mod tests' crates/storage/src/columnar/*.rs` 只命中其余四文件）——写侧的正确性全部由真实文件上的集成用例承担（`columnar_roundtrip.rs` 的写读往返、`columnar_export.rs` 的导出对账），而不是靠模块内自说自话；本节因此不把 `writer` 计入「模块内单测」个数。上一版本文写的「五模块 31 passed」是错的，已按归档日志纠正。

## 3. 测试报告

**（a）PoC 结论的落地对照**

| ADR-004 / POC-07 结论 | 本轮实装 | 证据 |
| --- | --- | --- |
| 分块列式 + deflate，块 65 536 行 | `FORMAT_VERSION = 1`、`COMP_DEFLATE`、块默认值 | `schema::tests::block_size_defaults_match_adr_004`（**默认值直接断言 ADR 数值**，改 ADR 不改代码会红） |
| 块级 min/max 统计做谓词下推 | 块头统计 + 跳块 | `reader::tests::skip_counters_show_block_pruning_is_real`、`range_predicate_keeps_only_overlapping_blocks`、`predicate_pushdown_skips_blocks_without_losing_rows` |
| 提交点唯一（manifest 原子切换） | 写完回读逐块 CRC 才进清单；compaction 原子换单 | `engine_accumulates_parts_into_one_manifest`、`compaction_merges_parts_without_losing_rows_or_order`、`compact_merges_parts_and_switches_the_manifest` |
| part 不可覆盖写 | 已存在即拒 | `part_files_are_not_overwritable`、`compact_refuses_to_overwrite_existing_output` |
| 不用 mmap（D-14） | 读侧统一有界 `read` | `reader` 无 mmap；POC §12 第 4 条已声明 mmap 未获验证 |

**（b）格式正确性（防「安静少几行」）**

`payload_bit_flip_is_caught_by_block_crc`、**`header_bit_flip_is_caught_even_for_skipped_blocks`**（被跳过的块也受 `head_crc` 保护——跳块决策建立在统计字节上，若统计被改写表现是安静少行，故块尾额外存 `head_crc`/`head_len`）、`truncated_tail_is_not_read_as_a_valid_file`、`corrupted_and_truncated_files_are_refused`、`verify_file_rejects_summaries_that_do_not_match_the_part`、`missing_part_files_are_listed_not_panicked`、`absent_column_matches_is_null_only`（列缺失＝NULL 语义，不是匹配失败）。

**（c）写读无损与投影**

`every_field_value_survives_the_write_read_round_trip`（四类列 Integer/Real/Text/Blob 逐字段还原）、`projection_returns_exactly_the_requested_columns`、`projection_narrows_columns_and_unknown_columns_are_rejected`、`unknown_filter_and_projection_columns_are_rejected`、`scan_round_trips_and_checks_record_count`、`inspect_reports_blocks_and_zone_map_stats_without_decoding`（不解码即可拿块摘要与 zone map）。

**（d）Schema 与演进**

`catalog_schema_follows_the_ddl_authority`（**列式 schema 的权威来源是 SQLite 建表目录**，两处漂移即红）、`evolution_classifies_additive_and_conflicting_changes`、`kind_tags_are_stable_and_ddl_maps_all_types`（类型标签按位不随定义顺序变）、`columns_are_sorted_and_deduplicated_by_name`、`infer_rejects_type_conflicts_and_empty_input`、`validate_rejects_unknown_column_and_type_mismatch`、`manifests_are_bound_to_one_dataset_version`。

**（e）trait 边界与「不伪造成功」**

- `backend_trait_is_object_safe_and_both_kinds_are_reachable`（`ColumnarStore` 对象安全，两种后端均可dyn 可达）；
- **`unimplemented_arrow_never_fakes_success_through_the_trait`** —— Arrow 臂在离线不可得的情况下**只占位不谎报**：通过 trait 调用返回明确的 `NotSupported`，不会返回空批次伪装扫描成功（这是本轮拒绝掉的最常见偷懒写法）；
- `store_errors_propagate_instead_of_becoming_silent_success`、`row_count_and_dataset_conflicts_fail_loudly`、`schema_and_payload_mismatches_are_refused_before_io`（**IO 前**拒）、`pushdown_is_observable_through_the_backend_and_matches_brute_force`（**下推结果与暴力全扫逐行相等**——排除「下推偷结果」造成的假快）、`backend_identity_defaults_stay_consistent`、`chunked_backend_writes_and_scans_through_the_trait`、`unknown_schema_id_falls_back_to_inference`。

**（f）写路径接入与 SQLite↔列式逐行对账（本轮关闭 D-10）**

原偏差 D-10 是「列式只有读路径、没有写路径」，会让 §4.3「SQLite 不承担高频原始事件唯一存储」只剩半边。本轮实装 `ColumnarExporter::export()`：终态闸门 → `plan()` 两遍预演 → 两阶段批次登记 → 分块写 part → 在盘检查 → **独立回读逐行摘要对账** → `txn.commit()` 原子切版本；六种失败路径一律 `abort()` 且不落新版本。

| 用例（`crates/data-access/tests/columnar_export.rs`，9 passed） | 钉住的行为 |
| --- | --- |
| `exporting_events_produces_columnar_parts_that_reconcile_row_by_row` | 导出后列式副本与关系层**逐行摘要相等**（非仅行数相等） |
| `merged_parts_still_reconcile_row_by_row` | §8.5 小文件合并后对账仍成立（合并不得改语义） |
| `a_second_export_appends_and_keeps_the_previous_version_queryable` | 副本可重建，且旧版本仍可读 |
| `the_export_refuses_an_empty_dataset` | 空数据集不产「零行成功」 |
| `a_tampered_part_fails_the_independent_recheck` | 回读对账独立于写侧内存状态，篡改必失败 |
| `a_write_failure_aborts_the_batch_and_lands_no_version` | 写失败 → 批次 ABORTED、无新版本 |
| `a_published_but_uncommitted_export_is_recoverable` | 断电点：已发布未提交可由恢复流程补完 |
| `a_vanished_part_after_publication_is_flagged` | 清单在册文件不在盘 → 显式降级而非静默通过 |
| `archive_to_columnar_lands_parts_and_writes_the_sidecar` | ADR-004 N3「归档即转列式」落 part + 旁挂清单 |

端到端证据（真实导入数据，非合成行）：`crates/application/tests/import_e2e.rs::imported_events_get_a_columnar_copy_that_reconciles_row_by_row` —— GD-P21 夹具导入产生的 **17 296** 行 `event_record` → **9** 个 part（尾 part 1 296 行）→ 逐行摘要两侧相等 → `event_type=GC_EVENT` 谓词下推列式与关系层同数 **402** → 批次 `COMMITTED` → 导入版本 v1 的清单未被导出改写 → 二次导出可重建。该用例**当场抓出两个真缺陷**（不是测试写错）：

1. **NULL 归一**：关系层 `read_row` 会把 NULL 键物化成列、列式 reader 不写回 `FieldValue::Null`，不归一则**任何含 NULL 的行**对账都失败。修成「NULL 与键缺席产出相同字节」，并由夹具里那 3 行无装饰器 GC 行做端到端检验（`null_and_absent_mean_the_same_row`）。
2. **完整性不得被导出抬升**：`BatchStore::commit` 原先硬编码 `complete = true`，一次后台导出会把解析降级留下的 `PARTIAL` 数据集静默变成 `READY`。修法是把完整性判定提为契约的一等参数（`traits.rs::BatchStore::commit(..., complete: bool, ...)`，文档明写「不是每个提交点都是一次新的导入判定」），导出侧与崩溃补提交侧都按 `!matches!(state, DatasetState::Partial)` 传值，回归用例见 `crates/storage/tests/crash_recovery.rs::completing_a_commit_does_not_upgrade_a_partial_dataset`。

## 4. 测试数据版本

格式版本常量 `FORMAT_VERSION: u16 = 1`；魔数 `JCOL`/`JBLK`/`JCFT`；目录项 `DIR_ENTRY_BYTES = 20`、块尾 `BLOCK_TAIL_BYTES = 20`、文件尾 `FOOTER_TAIL_BYTES = 24`。集成用例用 1 000 ~ 5 000 行 `EntityRow` 生成跨块数据（块大小 65 536 时仍显式构造多 part 以覆盖跨块路径）。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；flate2（zlib 后端，纯 Rust 可用）；全部读写在 `TempDir` 真实文件上，`data-format` 侧的接入验证走 `cargo test --offline -p jpa-data-format`。

## 6. 性能数据

选型数值来自 POC-07（100 万行 × 3 重复 × 三臂）：B-hybrid 落盘 18 971 575 B = A 的 12%，bulk-write 392 136 行/秒，最终轮下推「后 10% 时间窗：读块 3、跳块 13」。见 `poc/reports/POC-07-实验报告.md` §8/§9.5 与 `docs/reports/evidence/20261129T153953Z/12-poc-07.log`。**注意两处不可外推**：(1) PoC 的 B 臂在 method 列用了**字典编码 + 位图**，产品格式 v1 未实装字典编码，因此 B 臂 method/thread 场景数字不能直接当作产品性能；(2) §9.5 记录了最终轮 B `concurrent-read` 202.56 ms 超门槛（≤181.91 ms），DoD-4 判 `PASS_WITH_LIMITATIONS`。

## 7. 已知限制

1. **未实装的列式能力**（`columnar/mod.rs` 顶部已明文登记，P3 换 Parquet 时补齐）：嵌套类型、**字典编码**、RLE、ZSTD/LZ4、延迟物化、列裁剪之外的表达式下推。
2. **Arrow/Parquet 未进测量路径**：本机 cargo 缓存无该两 crate（登记 R-22），故 ADR-004 的「Parquet 对照臂」为 `NOT_COMPARABLE`；替换点仅以 `ColumnarStore` trait 保留，未做真实 Parquet 读写。
3. **自研格式与 Parquet 的语义差异**（登记 R-25）：无 page/column-chunk 分层、统计仅 min/max/null_count、无 Spark/Trino 等外部引擎可读性——即**导出的 `.col` 文件只有本工具认识**，跨工具互操作不在本轮范围。
4. `compaction` 不删除被取代的旧 part（`compact_does_not_delete_superseded_files`）——回收交给 WP-P2-010 的 cleanup 两步闸门，避免合并与删除同时出错。
5. 内存映射读未验证（POC §12 第 4 条），本轮不得引用 PoC 数字声称 mmap 可行。
6. **产品入口只到 data-access 层**：`ColumnarExporter` / `archive_to_columnar` 是库调用，面向用户的 CLI / 桌面 `export` 命令、自动触发策略（数据量阈值 / 窗口大小）属 P4 形态层，已列入 `JPA-P2-首轮交付物清单.md` §8 第 1 项；同时按 ADR-004 D1/N2，列式是「按需产物」而非导入的同步落点，因此导入流水线内**故意不**包含列式写入分支。
7. **无随机字节 fuzz**：列式负例只针对本工具 `JCOL` v1 的 CRC 布局（块头 / 块尾字段、全零或超大头部长度未做边界 fuzz），已排期 P3。

## 8. 验收结论

**ACCEPTED（带限制）**。判定依据：清单要求的「按 PoC 结论实现列式方案」已落成真实文件格式（三个魔数、显式版本、CRC 覆盖头与尾、目录与清单），写读无损与谓词下推均有**与暴力扫描对账**的等价性证据；异常路径（篡改/截断/缺文件/未知列/schema 冲突）全部有负例；Arrow 缺位时选择**显式 `NotSupported` 而非空结果伪装成功**。本轮额外把写路径接入上层并拿到**真实导入数据的逐行对账证据**，因此 D-10 关闭。§6/§7 主动披露了字典编码缺失、并发读超门槛、写侧无模块内单测三点不利事实，因此该结论不是「全项达标」而是「实现成立、性能门槛一项待复测」。
