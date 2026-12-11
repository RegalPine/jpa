# WP-P3-006 GC Log Parser —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §8 `JPA-WP-P3-006`（实现受支持 JDK 版本的 GC Log 解析）为准，本轮把「受支持版本」展开为可验收清单：Unified / Legacy 两代格式识别、收集器差异、装饰行与未解析行记账、时间与锚点语义、截断与轮转处理。规范来源 `JPA-01-005`、`JPA-02-005`、`JPA-03-008`。

## 1. 代码版本

Git `25ce913` + Stage B 未提交工作区改动。workspace `0.5.0`。实现位于 `crates/parser-gc-log/`（`grammar.rs` 行法、`detector`/分类、`UnparsedLine` 质量记录）；门面再导出在 `crates/data-format/src/lib.rs`。采集脚本 `tests/fixtures/scripts/collect-gc-variants.sh` 产 GD-V1~V6。

## 2. 构建结果

唯一 Stage B 门禁轮 `docs/reports/evidence/20261201T095850Z/` 全 PASS。本包直接目标：**`jpa_parser_gc_log` lib 28 passed**、`tests/fixtures_real.rs` 9（含 `gc_log_version_matrix_is_parsed_and_reconciled`）、`tests/fuzz_regressions` 相关 2 条（在本 crate lib 内）；全库定稿 1 403 passed / 74 目标 / 3 ignored / 0 failed。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 版本/格式判定 | `classify_separates_unified_and_legacy_and_rejects_other_text`、`detect_uses_header_evidence_and_rejects_foreign_input`、`jdk8_g1_legacy_lines_still_read_as_legacy_jdk8`、`version_matrix_follows_spec_declared_tiers`、`gc_log_version_matrix_is_parsed_and_reconciled` | Unified 与 Legacy 由**头部证据**判定并拒绝第三种文本；版本矩阵按规范声明的档位走；与 GD-V 的实测计数对账 |
| 收集器语义 | `collector_detection_uses_the_jvm_own_words`、`gc_init_lines_are_diagnostic_metadata_and_detect_collector`、`concurrent_phase_is_not_counted_as_pause`、`unrecognized_action_words_stay_unknown`（`gc_log_normalization` 同族） | 收集器取自 JVM 自述而非猜测文件名；并发阶段 ≠ 停顿（直接影响 P95 口径）；未识别动作词保持 unknown |
| 行法与归属 | `unified_cycle_merges_start_and_close_by_gc_id`、`legacy_single_line_cycle_keeps_missing_gc_id_visible`、`phase_line_without_gc_id_is_not_retyped_as_declaration`、`bare_tag_declaration_line_is_metadata_not_phase`、`rotation_starts_new_segment_and_does_not_merge_across_segments` | 跨行周期按 GC id 合并；Legacy 单行周期缺 id 时**保持可见**而不是补 0；轮转切段不跨段合并（跨段合并会把两次 GC 算成一次） |
| 不丢不造 | `undecorated_lines_are_kept_not_dropped`、`unparsed_line_records_carry_their_own_quality_issue`、`truncated_log_marks_partial_and_never_fabricates_duration`、`unitless_duration_is_flagged_and_never_guessed`、`unknown_paren_positions_are_reported_not_silently_mapped`、`non_utf8_bytes_keep_offsets_and_do_not_abort` | 未装饰行、未解析行、无单位时长、未知括号位置全部进质量记录；截断日志标 PARTIAL 且不编时长；非 UTF-8 保持字节偏移 |
| 时间锚点 | `missing_wall_clock_is_derived_from_anchor_with_uncertainty`、`naive_wall_clock_without_assumption_yields_no_absolute_time`、`cancel_stops_early_and_reports_cancellation` | 缺墙钟时从锚点派生**并带不确定度**；裸时间戳在无假定情况下不产出绝对时间（不假装知道时区） |
| 位置可追溯 | `every_record_carries_position_and_parser_identity`、`batch_size_controls_flush_count` | 每条记录带行/字节位置与解析器身份；批次大小只影响 flush 次数不影响内容 |
| fuzz 转写 | `usage_scan_never_stops_inside_a_multibyte_char`、`a_full_line_with_junk_after_the_arrow_still_parses_end_to_end` | 见 `docs/reports/fuzz/P3-Fuzz-基线.md` §4.3 #8 与反证（夹具行必须无容量括号才复现） |

## 4. 测试数据版本

**GD-V1~V6 是本轮新增的真实采集矩阵**（非 synthetic，README §4.6 登记）：

| 样本 | JDK | 收集器 | 形态 | 体积 / 行数 | 关键期望值 |
|---|---|---|---|---|---|
| GD-V1 | 8u202（x86_64） | Parallel | Legacy `-Xloggc` | 51,708 B / 353 | `legacy_pause_count=338`、`unparsed_line_count=13` |
| GD-V2 | 8u202（x86_64） | G1 | Legacy `-Xloggc` | 223,005 B / 4,061 | `legacy_pause_count=750`、`unparsed_line_count=3,309` |
| GD-V3 | 21.0.13.1（arm64） | Parallel | Unified `-Xlog:gc*,safepoint` | 504,215 B / 3,526 | `collector_pause_count=500`、`unparsed=0` |
| GD-V4 | 21.0.13.1（arm64） | ZGC（非分代） | 同上 | 817,612 B / 6,116 | `collector_pause_count=453`、`unparsed=0` |
| GD-V5 | 21.0.13.1（arm64） | Shenandoah | 同上 | 1,413,347 B / 12,459 | `collector_pause_count=384`、`unparsed=0` |
| GD-V6 | 21.0.13.1（arm64） | Serial | 同上 | 305,119 B / 2,152 | `collector_pause_count=304`、`unparsed=0` |

另有 GD-002（unified GC Log 38,403 B）与 GD-S03/S04/S06/S07 场景样本。GD-V 段修复过程中发现并修掉一处交付缺陷：`meta.yaml` 缺 `file:` / `expected:` 键导致 `verify.sh` 全量模式 6 项红（⇒ 清单 D-36 关联），现 `tests/fixtures/scripts/verify.sh --index` 170 条断言全绿。

## 5. 测试环境

Darwin 26.6.2 arm64；rustc 1.99.1；`cargo test --offline -p jpa-parser-gc-log --all-features`。JDK 21.0.2/21.0.13.1（arm64）+ JDK 8u202（x86_64 经 Rosetta）。**本机不存在 JDK 11/17/25**，Unified 日志在 9~17 之间的字段差异未实测。

## 6. 性能数据

`jpa_parser_gc_log` lib 28 用例合计 **0.00 s**（夹具是内存切片）；对 GD-V2（223 KB / 4,061 行）与 GD-V5（1.4 MB / 12,459 行）的实际解析吞吐未做基准——`JPA-08-004` 大规模 GC 日志压测属 P8。本轮唯一的规模性证据是**计数闭合**：GD-V2 的 3,309 行未解析是 JDK 8 G1 的 region 明细行，按 `INDEX.csv` 声明并被交叉基准覆盖，因此「未解析率 81%」这个数字是**已知且被记账的**，不是失控。

## 7. 已知限制

1. **JDK 11/17/25 一律记限制**（计划 §11）：版本矩阵只有 8 与 21 两端，中间的 Legacy→Unified 过渡字段差异未测（⇒ R-36 同类）。
2. **ZGC 分代模式未采**：GD-V4 是非分代 ZGC；JDK 21 的分代 ZGC 与本机 JDK 21.0.2 的默认性未构成样本。
3. **未解析行不追求归零**：Legacy 格式的 region 明细行本轮不解析为结构记录，只记账与保留原文；把它们全解出来属 `JPA-04-006` GC 分析引擎范围。
4. **Rosetta x86_64 JDK 8**（⇒ R-38）不代表真实 x86 硬件上 JDK 8 的日志行为（时间戳精度、GC 线程命名可能不同）。
5. 安全/多行周期（同一 GC id 跨多行且被日志级别前缀打断）由 `validate_flags_suspected_multi_line_or_truncated_input` 只做**可疑标记**，不做恢复解析。

## 8. 验收结论

**ACCEPTED**（带 §7 限制）。判定关键在 §16.3 第 4/6/7 条：证据不是「跑通了 GD-002 一份」，而是六份真实 JDK/收集器矩阵各自拿到与 `INDEX.csv` 声明一致的逐数字对账（`gc_log_version_matrix_is_parsed_and_reconciled`），且失败面（未解析行、截断、无单位、缺墙钟）都有专门的记账用例而非静默丢弃。§7 第 1/4 条是环境缺口，按限制登记不外推。
