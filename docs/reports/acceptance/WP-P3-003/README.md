# WP-P3-003 JFR Parser —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §8 `JPA-WP-P3-003`（JFR 文件结构和事件解析）为准，本轮细化到：chunk 头、常量池、事件流、value/field 解码、元数据表、时间戳与 sequence、非法输入分类、外部工具交叉校验（接 ADR-005）。规范来源 `JPA-02-003`、`JPA-03-003`、ADR-005（D1~D8）、POC-03 报告。

## 1. 代码版本

Git `25ce913` + Stage B 未提交工作区改动。workspace `0.5.0`。实现位于 `crates/parser-jfr/`：`chunk.rs`（chunk 头唯一权威）、`native/`（11 个模块：`reader/constant_pool/metadata/decode/fields/event/value/records/strings/timestamp/synth`）、`normalizer.rs`、`parser.rs`（主路径已切自研，外部 `jfr` 工具仅用于交叉校验）、`tool.rs`、`stack_trace.rs`、`print_json.rs`。

## 2. 构建结果

唯一 Stage B 门禁轮 `docs/reports/evidence/20261201T095850Z/` 全 PASS。本 crate 规模：**`jpa_parser_jfr` lib 172 passed**（含 `native::*` 各模块单测）+ `tests/fuzz_regressions.rs` 3 + `jpa_data_format/tests/fixtures_real.rs` 9 + `tests/facade.rs` 3；全库定稿 1 403 passed / 74 目标 / 3 ignored / 0 failed。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| chunk 头（唯一权威） | `parses_all_header_fields_big_endian`、`final_chunk_flag_is_read_from_byte_67`、`file_state_is_byte_64_not_the_whole_word`、`magic_search_requires_plausible_version`、`rejects_bad_magic_and_unsupported_version`、`zero_metadata_position_yields_none` | 头字段按字节位置读取，不用整词 reinterpret；魔数搜索必须伴随版本合理性判定（防把事件体内的巧合字节当 chunk 边界） |
| 恢复式扫描 | `recovering_walk_reports_lie_about_size`、`recovering_walk_clamps_truncated_tail_to_eof`、`recovering_walk_does_not_loop_forever_on_zero_size`、`recovering_walk_visits_both_chunks_of_a_legal_multi_chunk_file`、`strict_walk_classifies_spurious_magics_as_snapshots`、`non_snapshot_magic_inside_chunk_still_flags_unexpected` | 两条视图（严格 / 恢复）都有独立断言；`chunkSize=0` 不死循环；声明尺寸撒谎被点名而不是静默截断 |
| record 解码 | `single_chunk_decodes_events_pools_and_metadata`、`multi_chunk_file_walks_every_chunk`、`pool_failure_still_decodes_events_with_unresolved_refs`、`same_metadata_id_with_different_table_is_a_collision`、`garbage_metadata_event_is_reported_not_panicked`、`concatenated_recordings_are_reported_as_structural_issues`、`event_before_chunk_start_is_flagged_not_dropped` | 常量池失败只降级引用解析、不放弃事件；`(chunk, type id)` 键（ADR-005 D3）把跨表同 id 识别为冲突；结构问题显式上报 |
| 时间/序列语义 | `divisor_is_integer_division_of_ticks_per_second`、`half_gigahertz_truncates_like_java_long_cast`、`zero_divisor_saturates_and_is_flagged`、`negative_delta_is_flagged_not_dropped`、`sequence_encoding_deltas_reconstruct_arrays`、`cross_chunk_reuse_keeps_previous_value_but_counts_it`、`same_chunk_duplicate_counts_and_prefers_newer_value` | tick→ns 换算按 Java `long` 整除语义（不是浮点）；除数为 0 / 负偏移这类荒谬输入一律饱和并记账；序列差值编码可重建数组；跨 chunk 复用常量既保留旧值又计数（ADR-005 D4 表摘要复用） |
| 预算与降级 | `event_limit_stops_walk_and_is_visible`、`keep_events_false_keeps_counters_only`、`missing_metadata_position_degrades_only_that_chunk`、`empty_buffer_is_fatal_error`、`last_chunk_without_final_flag_is_flagged` | 降级只影响该 chunk，不连坐整份文件；预算停止是可见状态 |
| **独立证据对账** | `gd001_parser_event_counts_agree_with_the_tool_summary`（真实 `jfr summary` 输出）、`gd001_golden_and_test_constants_do_not_drift`、`gd001_jfr_satisfies_every_index_clause_or_proves_degradation`、`provenance_distinguishes_native_from_cross_check`、`native_chunk_records_stay_provenance_native`、`unsupported_event_schema_is_recorded_not_dropped` | ADR-005 D7 的硬约束：**验收必须绑独立证据**。计数与 `jfr` 工具对齐、provenance 区分自研与交叉校验、未支持 schema 记账不丢 |
| fuzz 转写 | `u64_max_offsets_at_nonzero_chunk_start_saturate_instead_of_wrapping`、`scan_chunks_recovering_reports_instead_of_panicking`、`full_parse_of_max_offset_chunk_survives_both_modes` | 见 `docs/reports/fuzz/P3-Fuzz-基线.md` §4.1 #3/#4 + §4.2 反证 |

## 4. 测试数据版本

真实样本：GD-001（JDK 21 Homebrew OpenJDK 录制的 JFR，651,633 B）、GD-S01~S10 中的 JFR 场景、以及 POC-03 采集的 **18 份损坏/截断语料**（`poc/poc-03-jfr/`）与 JDK 8（8u202 x86_64/Rosetta）实测录制。两份多 chunk 证据源由真实录制字节拼接而成（不是生成器产物）。独立对照工具：`jfr summary`（JDK 21）；已知该工具在多 chunk 上会**自身错报**（POC-03 实测 `two.jfr` 报 3/156，拆分后为 2/133 + 2/46），故对账以逐份原始文件为准。

## 5. 测试环境

Darwin 26.6.2 arm64；rustc 1.99.1；`--offline`。JDK 21.0.2（arm64，主验证环境）+ JDK 8u202（x86_64 走 Rosetta）。`crates/data-format` 仍作为门面再导出（`tests/facade.rs` 3 用例守住再导出面），旧路径的兼容层已由 B-1 拆分取代。

## 6. 性能数据

本轮未做 JFR 解析吞吐基准：`JPA-08-003`（采集开销）与 `JPA-08-004`（大规模数据）的量化在 POC-08 侧以「合成规模 S0~S4」完成，未针对 record 级解码单列。可用读数：`jpa_parser_jfr` lib 172 用例合计 4.32 s（含 GD-001 全量解码用例）；fuzz 侧 `parse_jfr` 的 `exec/s ≈ 7`（`docs/reports/fuzz/P3-Fuzz-复跑证据.txt`）——这个数字**同时是本包的性能弱点**：64 KiB 输入下每次都要扫整个 chunk，说明解码路径没有做到「按声明偏移直接跳读」。已记入 fuzz 基线 §8.2 与残留项，不在本轮顺手优化。

## 7. 已知限制

1. **格式依据是逆向 + 实测，无公开稳定规范**（⇒ 新增风险 R-36）：跨 JDK 版本 / 跨发行版（Azul、Zulu、GraalVM）的 record 布局差异未测，本机只有 JDK 21 与 8。ADR-005 D6 的 JDK 11/17/25 能力矩阵未就位（R-13）。
2. **JDK 8 的 JFR 是 x86_64 Rosetta 实测**（⇒ R-38），不代表真实 x86 硬件与真实 JDK 8 部署形态。
3. **未支持 schema 走 `Unsupported` 记账**，不是解码成功：GD-001 上仍有事件类未映射到统一模型（对账口径见 WP-P3-004 的 `gd001_normalization_closes_the_ledger`）。
4. **大文件流式**：POC-03 §6.5 第 4 条门槛在 Stage A 标 `NOT_RUN`，改由 POC-08 口径补判，本包未实现独立的分块流式 API。
5. 交叉编译（Linux）未验证运行时正确性（⇒ R-40）：门禁轮的 `05-release-build` 只覆盖本机 target。

## 8. 验收结论

**ACCEPTED**（带 §7 限制）。判定关键在 §16.3 第 4/7 条：本包最硬的证据不是自测通过，而是 `gd001_parser_event_counts_agree_with_the_tool_summary` 把自研解码结果与**外部工具**的同批计数对上，并且 `provenance_distinguishes_native_from_cross_check` 保证这个来源区分不会被后续处理抹平。非法输入按 ADR-005 D5 三分类处理且每条都有落库去向（`unsupported_event_schema_is_recorded_not_dropped`）。§7 第 1/2 条是本轮不可消除的外部依赖缺口，按限制披露而非外推。
