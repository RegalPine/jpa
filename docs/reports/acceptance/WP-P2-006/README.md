# WP-P2-006 Evidence 基础模型 —— 验收证据

依据 `JPA-09-002` §16.2；实现清单 §7 `JPA-WP-P2-006`：Finding、Evidence、Provenance、Confidence、Quality、关联关系。规范来源 `JPA-02-010`、`JPA-02-012` §21、`JPA-02-011` §15.2/§15.3。

## 1. 代码版本

Git `7b52afaf2f2a5c10a23722e72ef3215b107e679`（main）+ 未提交工作区改动，workspace `0.3.0`。实现位于 `crates/domain/src/{finding,quality,relation}.rs` + `crates/kernel/src/{provenance,confidence}.rs`；落库通道为 `finding` / `evidence` / `correlation` 相关映射。

## 2. 构建结果

五步门禁 PASS；定稿轮全库 1123 passed / 0 failed（`docs/reports/evidence/20261129T153953Z/`）；增补门禁轮 1 140（`docs/reports/evidence/20261130T010659Z/`，+17 来自 WP-P2-009/010 列式写路径）；**本轮为补全 §24.2 溯源字段又新增 3 个用例 ⇒ 该轮 1 143 passed / 0 failed**（复验记录见 `docs/reports/evidence/POST-DOCS-VERIFY.txt` §8）；之后 WP-P2-011 的部分交付修复再 +1 ⇒ 最终交付态 **1 144**（同文件 §9，与本 WP 无关）。本 WP 自己的计数变化：`jpa-domain` 库内 **179 → 181**、`tests/serde_contract.rs` **13 → 14**、`tests/enum_cardinality.rs` 保持 19。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 契约 | `wp_p2_006_finding_evidence_quality_correlation_roundtrip` | Finding/Evidence/QualityAssessment 往返 + 关联元数据十一项（§15.3）逐项在 JSON 中可见 |
| 契约（负例） | `quality_report_roundtrip_and_has_no_aggregate_score` | §21.5：质量报告**不得**出现把多维度压成单一数字的 `score` |
| 基数 | `finding_enumerations_match_jpa_02_010`、`quality_issue_matches_jpa_02_012_s21_3`、`quality_dimension_matches_jpa_02_012_s21_2`、`correlation_type_matches_jpa_02_011_s15_2`、`correlation_infrastructure_cardinality`、`entity_type_matches_jpa_02_012_s24_1` | Finding 状态七值、质量问题十一类、质量维度九类、关联类型、实体类型十八类全部与原文对齐 |
| **单元（本轮新增）** | `provenance_ext_carries_section_24_2_fields` | 计划 §0 承诺的 §24.2 五字段真实存在于模型：`asset_id` / `raw_record_id` / `parser_version` / `transformation_version` / `parent_references`；`source_id` 从 `base.source.id` 读而不重复存；五个必填位**任缺其一**均判为不齐备；同一 `EntityRef` 不得重复计入上游集合 |
| **单元（本轮新增）** | `blank_text_does_not_count_as_traced` | `Some("")` 与全空格在数据上等于没填，不得过记录级完整性判定（只看「字段存在」会放行脏数据） |
| **契约守护（本轮新增）** | `wp_p2_006_provenance_ext_carries_section_24_2_fields`（`tests/serde_contract.rs`） | 五个字段名在序列化结果里逐个可见（改名会静默丢字段，编译器不报错）+ 往返等价 + **只含 `base` 的历史 JSON 仍可读回**（新字段全带 `#[serde(default)]`，不因加字段而打破已有数据） |
| 单元 | `locator_kind_labels_are_exactly_the_eight_spec_forms` | `EvidenceLocator::kind()` 八种形式与 §8.5 清单**逐个变体**同名同序，`UNLOCATABLE` 作为第九态**不在**八种之列（可区分「定位不到」与「八种之一」） |
| **集成** | `wp_p2_006_finding_and_evidence_roundtrip_through_sqlite` | Finding/Evidence 写库读回 `==`；`locator_kind`、`polarity`、`confidence`、`source_refs_json`、`evidence_type`、`source_locator`、`quality_state` 提升列真实存在 |

实现清单六项对照：Finding（`Finding{finding_id, title, finding_type, detected_at, severity, status, evidence_ids...}`，空标题构造失败）、Evidence（`Evidence{evidence_id, evidence_type, statement, source_locator, locator: EvidenceLocator, polarity, confidence, quality_state, source_refs}`）、Provenance（`Provenance::captured(SourceMetadata, DataLocation)` 带 §8.4 五类版本；诊断侧扩展 `ProvenanceExt` 同时携带 §8.6 证据链四段与 §24.2 记录级五字段，`Evidence.provenance` 即为 `Option<ProvenanceExt>`，经 `source_refs_json` 整段入库）、Confidence（`Confidence::new(0.8)` 区间 [0,1] 且 `value()`）、Quality（`QualityAssessment::new(...)` 七必填 + `QualityReport` 无聚合分数）、关联关系（`CorrelationMetadata::new(relation_id, source, target, CorrelationType, CorrelationMethod, Confidence)`）。

## 4. 测试数据版本

夹具：`GC 暂停时间超出历史基线`（`FindingType::Degradation`）、`Young GC 暂停 412ms`（来源引用 `app.jfr#rec=1842`）、`QualityIssue::MissingData` + `Severity::Medium` + `presence-check` 规则名、`CorrelationType::TemporalOverlap` + `IntervalOverlap` 方法 + 置信度 0.8。真实数据侧由 `import_e2e` 的 `a_row_returned_by_a_query_walks_back_to_the_exact_bytes` 提供可回溯定位器。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-domain -p jpa-data-access -p jpa-query --all-features`。

## 6. 性能数据

未做基准。`evidence.locator_kind` 之所以单独建列（而非从外部标签 JSON 里取）就是为了让证据形式可索引过滤，实测查询在 WP-P2-011 侧。

## 7. 已知限制

1. **`Finding` 无 root_cause 字段**：`JPA-02-010` 的根因陈述在 P8 根因引擎才出现，本轮**未**为凑列而新增伪字段（`finding.rs` 内留注释说明）。
2. `EvidenceLocator` 是 serde 外部标签枚举，序列化得到整段 JSON；因此 `kind()` 必须显式实现，否则落库只能存不可索引的 JSON 或 `format!("{:?}")`（后者会随代码重构漂移，已禁止）。
3. 置信度与不确定度是**并行字段**，未定义合成规则（合成单一分数会违反 §21.5 精神），报告层需分别呈现。
4. 关联关系的持久化在 `jpa-query::correlation` 侧（`correlation` 表），本包只提供模型与十一项契约。
5. `ProvenanceExt` 的 §24.2 五字段与其他领域对象一样**随 `source_refs_json` 整段入库**（`crates/data-access/src/entity_store.rs`），而非拆成 §24.2 同名五列；storage 侧的 `asset_id` / `raw_record_id` / `parser_version` / `transformation_version` / `parent_refs_json` 列由导入流水线（`import_pipeline.rs`）按它自己的记录结构填写。两边字段名一致但写入路径独立，因此**不能仅凭列名存在就断定领域值已落入这些列**。

## 8. 验收结论

**ACCEPTED**。六项清单齐备；三条最易被「顺手简化」的规范硬约束（§8.5 八种定位形式、§15.3 十一项关联元数据、§21.5 禁止聚合分数）都由**穷举式或反向**断言守住，并且 Finding/Evidence 经真实 SQLite 往返含 `locator_kind` 可索引列。§7 第 1 条明确拒绝伪造字段，属诚实性登记而非能力缺失掩盖。

**本轮收尾更正**：计划 §0 明确承诺「`Provenance` 以 kernel 版为基、补 §24.2 的 asset_id / raw_record_id / parser_version / transformation_version / parent_references」，而之前的 `ProvenanceExt` 只补了 §8.6 证据链字段——**该承诺当时未兑现**（是在把文档与代码逐字段对齐的完成审计里用字段名逐个 grep 拓出的，不是实现时发现的）。本轮已按原文补齐五个字段 + `source_id()` 访问器 + `record_traceability_is_complete()` + `push_parent()` 去重，并配三个用例（§3 本轮新增三行）。同时登记 §7 第 5 条的写入路径差异，避免把「列存在」误读为「领域值已落入该列」。
