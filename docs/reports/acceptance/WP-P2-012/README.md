# WP-P2-012 数据质量框架 —— 验收证据

依据 `JPA-09-002` §16.2；实现清单 §7 `JPA-P2-012` 七项：Missing Data、Duplicate Data、Invalid Timestamp、Invalid Unit、Incomplete Data、Corrupted Data、Unsupported Data。规范来源 `JPA-02-012` §21（21.2 质量维度、21.3 质量问题十一类、21.5 禁止聚合分数）、`JPA-07-005` §17.2。

## 1. 代码版本

Git `7b52afaf2f2a5c10a23722e72ef3215b107e679`（main）+ 未提交工作区改动，workspace `0.3.0`。模型在 `crates/domain/src/quality.rs`（16 变体 + 十字段 `QualityAssessment` + `QualityReport`），持久化与判定在 `crates/query/src/quality.rs`，产生侧在 `crates/data-access/src/import_pipeline.rs`。

## 2. 构建结果

`domain::quality::tests` **13 passed**、`query::quality::tests` **8 passed**、基数守护 `enum_cardinality` 内 2 项（`quality_issue_matches_jpa_02_012_s21_3`、`quality_dimension_matches_jpa_02_012_s21_2`）、`import_pipeline` **16 passed** 中含质量落库用例。

## 3. 测试报告

**（a）七项清单逐条落点**（`QualityIssue::JPA09_002_ITEMS` 常量即这七项原文，`jpa09_002_items_all_map` 断言**每项都有映射且不为 `Unknown`**）

| 清单项 | 映射变体 | 落点说明 |
| --- | --- | --- |
| Missing Data | `QualityIssue::MissingData`（§21.3 原类） | 解析器缺字段时产出；`is_fatal_to_record` 按是否影响主键判定 |
| Duplicate Data | `QualityIssue::DuplicateData`（**扩展类**） | §21.3 未列该类，来源是 `JPA-09-002`；`from_jpa09_002` 显式标 `extension`，与 §21.3 十一类严格区分（`union_coverage_keeps_both_sources_and_marks_extensions`） |
| Invalid Timestamp | `QualityIssue::InvalidTimestamp` | **`breaks_traceability()` 为 true** —— 时间戳非法直接破坏可追溯性，与 §21.2 的 `Provenance` 维度对应 |
| Invalid Unit | `QualityIssue::InvalidUnit`（**扩展类**） | 单位口径错误（`JPA-02-012` §25.3 单位约定） |
| Incomplete Data | `QualityIssue::IncompleteData`（**扩展类**） | 与 `dataset::tests::mark_ingested_drives_state_by_explicit_completeness` 呼应：不完整必须由调用方显式声明 |
| Corrupted Data | `QualityIssue::CorruptedData`（**扩展类**） | `breaks_traceability()` 为 true；对应 WP-P2-008 的 `invalid` 完整性状态 |
| Unsupported Data | `QualityIssue::Unsupported` | 未知格式/版本不支持；`an_unrecognisable_file_fails_without_leaving_a_running_parse_task` 保证失败不留僵尸会话 |

**（b）模型完整性（防「质量退化成一句话备注」）**

`assessment_has_seven_mandatory_fields`（七必填字段缺任一构造失败）、`blank_method_or_unknown_subject_is_refused`（评估方法为空/主体未知一律拒）、`assessment_carries_schema_version`（质量评估自带 schema 版本，避免跨版本误读）、`quality_issues_are_eleven_plus_four_extensions`（16 = §21.3 十一 + 扩展四 + `Unknown`，**基数硬断言**）、`quality_dimensions_are_exactly_nine`、`profile_dimensions_are_eight_not_nine`（Profile 专属维度八类，与全局九类区分，防止「顺手复用」）、`profile_dimension_issues_are_total`（每个维度都有对应问题项，不留空维度）、`severity_reuses_kernel_levels`（严重度复用 kernel 等级，不另建一套）。

**（c）三条最容易作弊的红线**

- **§21.5 禁止聚合分数**：`report_groups_without_scoring`（质量报告只能分组列举，**不得出现把多维压成单一数字的 `score`**）、`quality_issues_map_to_kernel_states_without_scoring`、`quality_is_not_confidence` / `quality_state_is_not_derived_from_confidence`（**质量状态与置信度是两条独立轴，不得互相推导**）。
- **写入前置校验**：`seven_fields_are_all_required_before_persisting`、`incomplete_assessment_is_refused_before_write`（不完整的评估**在写库前**拒，不是写进去再修）、`fatal_issue_blocks_publication_and_worst_state_wins`（出现致命问题则数据集不得发布，多问题并存时取最差态）、`persisted_assessment_round_trips_all_seven_fields`（七字段落库读回全等）。
- **不发明标签**：`tag_lookup_rejects_invented_labels`（**未知标签直接拒，不做模糊匹配**）、`scaffold_reports_the_expected_cardinality`、`traceability_breaking_issues_are_identified`（哪些项破坏可追溯性是显式集合而非临时判断）。

**（d）真实产生侧（不是只定义枚举）**

- `parser_issues_land_in_data_quality_with_the_seven_fields` —— 解析器吐出的问题**真的落成七字段质量行**；
- `unmapped_issue_codes_stay_unknown_instead_of_being_guessed` —— 解析器给出未登记的 issue code 时落 `Unknown`，**不得猜成相近类别**；
- `quality_report_roundtrip_and_has_no_aggregate_score`（serde 契约）—— 契约层同样守 §21.5。

## 4. 测试数据版本

`QualityIssue::SPEC_LEN = 11`、`SPEC_TAGS`（§21.3 十一类原文标签）、`ALL = 16`；`QualityDimension::ALL.len() = 10` 而 `SPEC_TAGS.len() = 9`（多出的一个是本实现为「关联维度」单列的项，差异在 `quality.rs:577-578` 有断言说明）；`JPA09_002_ITEMS` 七项标签 = `JPA-09-002` §7 原文措辞（含空格的 `Missing Data` 等）。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-domain -p jpa-query -p jpa-data-access --all-features`；落库路径走真实 SQLite（`crates/query/src/quality.rs` 写 `data_quality` 表）。

## 6. 性能数据

未做基准。质量行的写入与事件行同批提交（`an_import_lands_asset_source_task_records_and_locations` 一次导入内完成），因此质量开销随解析量线性增长；**未测**超大问题集（>10 万条质量问题）的查询与分组聚合表现。

## 7. 已知限制

1. **四类扩展（Duplicate/Invalid Unit/Incomplete/Corrupted）不在 `JPA-02-012` §21.3 十一类之内**，来源是 `JPA-09-002` 的 WP-P2-012 清单——这是两份规范的口径差异，本实现取并集并**显式标注扩展来源**，不谎称全部出自 §21.3（登记偏差 D-9）。
2. 质量规则的**自动检测器只覆盖导入路径**（解析器 issue 映射），运行期异常检测（如「同一时间戳重复出现」的主动扫描）属 P4 的 `JPA-04-011` 性能异常检测规范，本轮不交付。
3. 质量维度与问题类型是**分类学**而非打分体系：报告必须逐项呈现，任何「综合质量分」都违反 §21.5；这会让 UI 需要额外设计（不能用一个进度条了事）。
4. `Unknown` 兜底会让「解析器新增了 issue code 但没登记映射」这种情况静默降级为 Unknown，仅靠 `unmapped_issue_codes_stay_unknown_instead_of_being_guessed` 与 `tag_lookup_rejects_invented_labels` 双向守住，**没有编译期强制**。

## 8. 验收结论

**ACCEPTED**。七项清单逐项可指认到变体、且有 `jpa09_002_items_all_map` 这样的**遍历式**断言（新增/删除映射会红）；三条红线（无聚合分数、质量≠置信度、不发明标签）以反向断言守住；最关键的是质量数据由**导入流水线真实产生并落库**，不是只有枚举定义（排除 §16.3「仅有类型定义/仅单元测试」）。§7 第 1 条把规范口径差异摆在明处而不是合并成一套自创分类。
