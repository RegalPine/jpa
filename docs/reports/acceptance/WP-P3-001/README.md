# WP-P3-001 文件识别与导入 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §8 `JPA-WP-P3-001` 为准，实现清单取自其「文件类型识别、校验、导入任务和数据源登记」加上计划 §7 的细化：完整性探测、导入登记（Asset/Source/Dataset 版本）、导入回执与可追溯性。规范来源 `JPA-03-001`、`JPA-07-004` §15、`JPA-02-012` §24.2。

## 1. 代码版本

Git `25ce913`（main）+ Stage B 未提交工作区改动（未提交路径数以 `JPA-P3-首轮交付物清单.md` §1 为唯一权威）。workspace `0.5.0`（P3 出口 bump）。实现位于 `crates/application/src/import_service.rs`（`ImportService` / `IntegrityProbe` / `InspectReport` / `ImportReceipt` / `DatasetReport` / `Traceability`），复用 `crates/data-access/src/import_pipeline.rs` 的登记链路。

## 2. 构建结果

唯一 Stage B 门禁轮 `docs/reports/evidence/20261201T095850Z/`（`--offline --no-poc`）：`01-fmt / 02-check / 03-clippy -D warnings / 04-test / 05-release-build` 全 PASS，定稿轮全库 **1 403 passed / 74 个测试目标 / 3 ignored / 0 failed**（增量自查同数：`POST-DOCS-VERIFY-P3B456F.txt`，`证据时效=FRESH`）。

## 3. 测试报告

三层证据，直接相关用例 **21 个**（`crates/application/tests/import_service.rs`）+ 端到端 9 个（`tests/import_e2e.rs`）：

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 识别 | `the_probe_reports_sha256_size_and_magic_at_offset_zero`、`a_magic_not_at_offset_zero_is_refused`、`text_carriers_have_no_magic_and_are_judged_by_content_evidence`、`the_dataset_type_follows_the_detected_format`、`text_carriers_are_locatable_by_line_binary_ones_are_not` | 魔数只在偏移 0 被承认；无魔数的文本载体按内容证据判定；「可定位性」按载体类型分列，不把文本与二进制混成一个 `bool` |
| 反证/拒绝 | `an_extension_disagreeing_with_content_is_reported_not_followed`、`an_unknown_type_label_lists_the_allowed_values`、`an_unreachable_path_is_refused_with_its_reason`、`a_type_and_dataset_combination_is_refused_before_any_write`、`an_unregistered_dataset_id_exits_as_target_not_found` | 扩展名与内容冲突时**报告而不跟随**；矛盾请求在写之前就被拒 |
| 边界与原子性 | `a_read_only_input_still_imports_while_an_unreadable_one_is_refused`、`a_budget_smaller_than_the_input_is_refused_before_any_write`、`a_rejected_file_leaves_no_asset_or_dataset_behind`、`concurrent_imports_never_leave_a_half_written_dataset`、`an_unsupported_sample_is_refused_without_touching_storage` | 五类负例（伪 JFR / 扩展名不符 / 只读 / 超预算 / 并发单写者）全部落到断言；被拒文件不留登记行 |
| 登记与版本 | `an_import_receipt_carries_the_dataset_version_and_fingerprint`、`importing_into_an_existing_dataset_bumps_the_version_and_keeps_v1`、`the_dataset_report_and_the_import_receipt_agree_on_partial`、`the_inspect_report_reuses_the_registry_detection` | 回执带 Dataset 版本与指纹；追加导入 bump 版本且保留 v1；`partial` 在两个视图里同值 |
| 端到端 | `one_import_lands_registration_parse_metadata_and_records`、`importing_leaves_the_registered_raw_bytes_untouched`、`the_fixture_files_still_satisfy_the_index_expected_summary`、`a_row_returned_by_a_query_walks_back_to_the_exact_bytes` | 一次导入同时落登记 + 解析元数据 + 记录；原始字节只读；查询返回的行能走回确切字节 |

退出码单源化是本包的一项真缺陷修复：`InspectReport::exit_code()` / `DatasetReport::exit_code()` 是唯一出处，CLI 不再自己排一份优先级表（⇒ 清单 D-34，原缺陷是 inspect 与 import 对同一种失败给不同码）。

## 4. 测试数据版本

全部夹具是**真实采集样本**，非 Mock：`tests/fixtures/INDEX.csv`（52 行 = 表头 + 30 GD-S + 6 GD-V + 15 其它）登记的 GD-001（JFR 651,633 B）/ GD-002（unified GC Log）/ GD-003（Thread Dump）与 GD-S01~S10、GD-V1~V6；`tests/fixtures/scripts/verify.sh --index` **170 条断言全通过**。负例夹具由 `synth` 路径构造且显式标注为合成（`crates/parser-jfr/src/native/synth.rs`），只用于结构性拒绝，不作为分析正确性依据（§16.3 第 4 条）。

## 5. 测试环境

Darwin 26.6.2 arm64（Apple M1，8 逻辑核）；rustc 1.99.1 / cargo 1.99.1 / clippy 0.1.99；全程 `cargo … --offline`；无 Docker、无 Linux 实机、无第二平台。JDK 21.0.2（Homebrew OpenJDK，arm64）用于夹具采集侧，本机不存在 JDK 11/17/25。

## 6. 性能数据

未对本包做量化基准：导入的开销主导项在解析（见 WP-P3-003/006/009）与存储写路径（P2 `POC-07` 已量化）。可用的量级参考取自同轮测试日志：`tests/import_service.rs` 21 用例合计 8.48 s、`tests/import_e2e.rs` 9 用例 72.56 s（含 GD-001 全量导入 + 列式对账）。这两个数**不作为性能指标**，只用于说明「预算拒绝路径没有把整份文件读完」。

预算控制的正确性以结构断言而非耗时证明：`a_budget_smaller_than_the_input_is_refused_before_any_write` 断言的是「拒绝时存储里 0 行」，不是「跑得快」。

## 7. 已知限制

1. **识别只覆盖三类载体**（JFR / GC Log / Thread Dump）。HPROF、OTLP、Profile 的识别分支属 P4~P6，本包遇未知类型一律显式拒绝而非猜测；不得把「拒绝正确」读成「已支持」。
   > **后续同步（不改写本节正文，只追注）**：Profile 识别分支随 **P4 Stage 1**、HPROF 随 **P5 Stage 1** 已交付，本条的「三类」已被后续轮覆盖。**P6 Stage 1** 把内置解析器清单从 5 → **6**（`jpa-parser-otel` 进入 `builtin.rs` 与门面重导出），但**不等于本条对 OTLP 已解除**：OTLP **无魔数**（`JPA-03-009 §18.2` 第 1 条），`OtelParser::detect` 现在一律**不认领**，内容证据判据随 `detector.rs` 在 **P6 Stage 3.2** 交付。因此当前状态是「**五类可解析 + 一类已注册但未开放识别**」；本条正文的「不得把拒绝读成已支持」对 OTLP 仍然成立。
   > **后续同步 2（P6 Stage 3，本条对 OTLP 的限制行解除）**：`jpa-parser-otel` 的 `wire.rs` / `messages.rs` / `json.rs` / `detector.rs` / `normalizer.rs` 五件已落地，`OtelParser::detect` 不再一律不认领——**OTLP/JSON 与 OTLP/Protobuf 两编码均由内容证据 + 必需字段回读双门槛认领**（证据级别 `Structure`，非魔数），`validate` / `parse` 同步从脚手架换成真实现，能力档位 `VersionSupport::Compatible`。因此当前状态是「**六类可解析**」。**未解除的部分**：① Metrics / Logs 信号本轮显式 `Unsupported` 只计数（P6 计划「明确不做」第 2 条）；② 判定证据只到 POC-12 自产导出器夹具（GD-P25~GD-P29），未接真实 OTel SDK 产物 ⇒ **D-96 / R-57**；③ 自研字段号表覆盖不全为已登记代价 ⇒ **R-59**，未知字段计数保留而非误读零值。本条正文的「不得把拒绝读成已支持」依旧成立，只是对 OTLP 而言拒绝面已收窄到上述三项。
2. **Dataset 版本是追加式的**：`importing_into_an_existing_dataset_bumps_the_version_and_keeps_v1` 只保证旧版本仍可读，未实现跨版本 diff 与回滚（WP-P3-011 数据质量产品化的范围）。
3. **指纹只到文件级**：`ImportReceipt::fingerprint_matches_probe()` 比较整文件 sha256，不做分块指纹；超大导入文件的增量复用未实现（`JPA-03-001` 的分块语义留下一轮）。
4. 单写者并发（SQLite）由 `concurrent_imports_never_leave_a_half_written_dataset` 守住「不留半份」，但**不含吞吐**结论；R-24 的写侧排队仍开放。
5. **导入面覆盖到 JDK 8 臂，但结论不覆盖 x86 硬件**：GD-V1 / GD-V2（目录名即 `jdk8-darwin-x86_64`，经 Rosetta 采集）与 JDK 21 样本走同一导入路径，所以「识别与完整性校验正确」包含 JDK 8 输入；但这些样本**不代表真实 x86 硬件行为**（计划 §6 硬要求 ⇒ **R-38 / D-52**），且 JDK 8 臂根本不含 JFR 通道（v0.9 显式 UNSUPPORTED ⇒ **D-48**）。

## 8. 验收结论

**ACCEPTED**。判定关键在 §16.1 第 5/6 条与 §16.3 第 5/7 条：五类负例 + 预算边界都有落库后果断言（不只是返回错误串），且端到端用例把「查询返回的行 → 原始字节」这条回溯链钉死，解析产物可逐记录回溯（DoD-2）。§7 第 1 条是范围边界而非缺陷；第 3 条是分块采集的前置缺口，已登记给 WP-P3-011。
