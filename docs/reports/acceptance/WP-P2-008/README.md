# WP-P2-008 原始文件与证据登记 —— 验收证据

依据 `JPA-09-002` §16.2；实现清单 §7 `JPA-WP-P2-008`：原始文件登记、文件指纹、文件完整性、文件路径管理、数据集版本。规范来源 `JPA-07-005` §4.2（Raw Layer 不可变）、§17（数据完整性与校验：17.1 校验机制 / 17.2 完整性状态 / 17.3 数据损坏）、§19（数据安全与隐私）；`JPA-02-010` §8（证据定位形式）。

## 1. 代码版本

Git `7b52afaf2f2a5c10a23722e72ef3215b107e679`（main）+ 未提交工作区改动，workspace `0.3.0`。实现位于 `crates/storage/src/raw/{artifact,fingerprint,checksum,file_store}.rs`，集成证据在 `crates/storage/tests/raw_immutable.rs`。

## 2. 构建结果

五步门禁 PASS；`raw` 四模块单元测试 **20 passed**、`tests/raw_immutable.rs` **7 passed**，定稿轮全库 1123 passed / 0 failed（归档 `docs/reports/evidence/20261129T153953Z/`）；交付态 **1 140 passed**（增补轮 `20261130T010659Z`，+17 来自列式写路径）；§24.2 溯源字段补全使全库达 **1 143 passed / 0 failed**（复验记录 `docs/reports/evidence/POST-DOCS-VERIFY.txt` §8），WP-P2-011 的部分交付修复再 +1 ⇒ 最终交付态 **1 144 passed**（同文件 §9）；三次增量均不在本 WP，`raw` 用例数始终未变。

## 3. 测试报告（五项清单逐条）

| 清单项 | 实现 | 关键用例 |
| --- | --- | --- |
| 原始文件登记 | `raw::artifact` 行模型（`asset_id` / 相对路径 / 字节数 / 指纹 / 权限位 / 采集时间 / 类别） | `row_round_trip_keeps_every_field`（逐列往返无损）、`missing_fingerprint_is_rejected_not_defaulted`（**缺指纹不得默认补空串**） |
| 文件指纹 | `raw::fingerprint`：SHA-256 全文 + 头尾分段摘要（大文件尾改也必须检出） | `bytes_and_file_fingerprints_agree`（内存字节与磁盘文件同指纹）、`fingerprints_are_tagged_and_stable`（`sha256:` 前缀标签）、`large_file_tail_change_is_still_detected_by_sha256`、`empty_input_still_yields_a_distinguishable_digest` |
| 文件完整性 | `raw::checksum` 按 §17.2 判定：valid / invalid（哈希不符并**报出差异**）/ partial（可写位未被关）/ missing（**不是 unknown**）/ 截断预检 | `intact_readonly_asset_is_valid`、`tampered_content_is_invalid_and_names_the_hash_gap`、`truncated_file_is_caught_before_hashing`、`missing_file_is_invalid_not_unknown`、`writable_bit_downgrades_to_partial_not_valid`、`content_only_check_rejects_untagged_checksum` |
| 文件路径管理 | `raw::file_store`：按类别落目录、只读位、同名不同内容 → 新版本路径、同内容去重、发布拒绝覆盖、删除需证据链为空 | `ingest_lands_in_category_dir_and_is_readonly`、`same_name_different_content_gets_a_new_version_path`、`same_content_imports_once_and_reports_dedup`、`publishing_to_an_existing_relative_path_is_rejected`、`remove_requires_empty_evidence_chain`、`verify_reports_tampering_and_read_refuses_corrupt_content`、`category_is_derived_from_extension` |
| 数据集版本 | 版本随 `DatasetManifest` 冻结，重导入生成新版本而非覆盖 | `reimporting_the_same_name_creates_a_new_version`、`identical_content_is_deduplicated_without_a_second_copy`；版本语义由 `dataset::tests::snapshot_freezes_version_and_detects_drift` 守住 |

不可变性主证据（DoD-3 的四类证据形态）在 `tests/raw_immutable.rs`：

- `parsing_writes_never_change_the_raw_bytes` —— **解析侧写了 5 000 行派生数据后，原始文件字节与指纹逐字节不变**（这是「原始层与派生层分离」的直接证据，不是断言返回值）。
- `direct_overwrite_and_truncate_attempts_are_rejected` —— 绕过 API 直接 `OpenOptions::write` / `set_len(0)` 均被拒。
- `registered_files_are_read_only_on_disk_and_in_metadata` —— 磁盘权限位与元数据登记**双向一致**。
- `symlinked_raw_path_refuses_to_hand_out_bytes` —— 原始路径被替换成软链时**拒绝交付内容**（不跟随符号链接读别人的文件）。

## 4. 测试数据版本

夹具为测试内生成的 GC 日志体（`gc_log_body(marker, lines)`，marker 逐轮不同以便尾部篡改检测）；篡改与截断由测试**直接对真实文件下 `write`/`set_len`/`rename` 到 symlink**，不使用 mock 返回码。指纹算法标签 `sha256:` 固定。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`tempfile::TempDir` 真实文件系统（APFS）。只读位以 `0o444` 施加，非 root 用户下生效；权限位语义在 Linux 上未实机验证（登记 R-26）。

## 6. 性能数据

未单独压测。POC-07 §10.2 的三臂 checksum 跨轮恒定（`0x5dded20ab5ece312`，最终轮十进制 `6764074633800770322` 与 `expected_checksum` 相等）证明指纹/摘要路径在 100 万行规模上确定；SHA-256 对大文件的耗时在 PoC 的 `index_ms` 内（A 1 574 ms / B 46 ms）。

## 7. 已知限制

1. **只读位是「尽力」而非强制**：同一 uid 的进程可随时 `chmod +w` 后改写。因此本层把可写位判为 `partial` 而不是当作攻击者不可越过——真正的防篡改需要文件系统 ACL / 只读挂载 / 外部 WORM 存储，未在本轮实装。
2. **未做跨工作区/跨卷扫描调度**：`consistency` 的八项检查（含本层的完整性判定）在 `crash_recovery` 中逐项验证，但没有定时任务真的周期性扫全库。
3. 路径管理**不跟随符号链接**（§19 的最小暴露面选择），因此也不支持把原始文件放在外部卷上按绝对路径引用（只有工作区相对路径）。
4. 去重仅按内容指纹全等，未做分块去重（content-defined chunking），重复大文件的存储收益上限为「整文件级」。

## 8. 验收结论

**ACCEPTED**。五项清单各有具名单测，且不可变性由**集成层的真实 IO 对抗用例**（解析后字节不变、直接覆盖被拒、截断被拒、软链拒绝交付）证明，满足 `JPA-09-002` §16.3 对「Mock 替代真实格式」「只验证正常路径」两条的排除要求。§7 第 1 条如实说明只读位的信任边界，未把「 chmod 建议」包装成「不可变保证」。
