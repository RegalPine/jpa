# WP-P4-003 Profile 质量检测 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §9 `JPA-WP-P4-003`（检测丢样、时间异常、栈缺失、权重异常**和数据不完整**）为准。计划 §Stage 2.3 把代码位置裁定为 `crates/analysis-cpu/src/quality.rs`（1 052 行）——理由是「解析侧可判定的四维」需要 domain 的 `SampleWeight` / `Stack` 断言作判据，而解析器 crate 不得依赖 domain（`JPA-09-003` §5.3 禁边）。规范来源 `JPA-02-003` §18、`JPA-08-003`。

## 1. 代码版本

Git `f35bc41`（main）+ P4 未提交工作区改动，workspace `0.5.0`。输出契约复用 domain 既有载体：`crates/domain/src/quality.rs:261` 的 `ProfileQualityDimension`（**八个** spec 标签）+ `crates/domain/src/profile.rs` 的 `QualitySummary` / `SamplingLoss`；本包只新增探测器与 `Category → Dimension` 映射（`quality.rs:80-83`、`maps_to`），**不自建第二套质量枚举**。

## 2. 构建结果

唯一 P4 门禁轮 `docs/reports/evidence/20261202T054051Z/`。本包直接目标：**`crates/analysis-cpu/tests/quality_profile.rs` 20 passed**、`jpa_domain` lib 195（含 `quality_summary_has_eight_dimensions`）、`jpa_analysis_cpu` lib 61；产品出口 `crates/app-cli/tests/cpu_analyze.rs` 的 `quality_reports_four_dimensions_and_never_scores` 同轮 PASS。全库同轮 1 843 / 95 / 5 ignored / 0 failed。

## 3. 测试报告

| 维度（官方五项） | 用例 | 证明内容 |
| --- | --- | --- |
| 丢样 | `absent_sampling_loss_report_is_a_finding_not_a_pass`、`reported_loss_keeps_count_ratio_and_reason`、`ratio_without_count_is_recorded_as_unknown_affected`、`fully_silent_loss_record_is_equivalent_to_absent` | 「采集器没报丢样」与「确实没丢」是两件事：缺声明出 finding 而不是判健康；只给比例不给条数时受影响量记 **unknown** 而不是造数 |
| 时间异常 | `session_time_inversion_is_reported_as_invalid_timestamp`、`missing_session_is_a_finding_because_time_windows_cannot_be_declared`、`sample_interval_inversion_and_order_are_counted_not_guessed` | 会话倒挂、样本间隔倒挂与乱序分别计数；声明频率与声明间隔不是倒数关系时判「两条时间元数据互相矛盾」（`quality.rs:755-760`）——不取其中一个当真相 |
| 栈缺失 / 数据不完整 | `sample_without_stack_blocks_aggregation_and_is_counted`、`dangling_stack_reference_is_high_severity`、`count_drift_between_header_and_frames_is_caught`、`truncation_without_recorded_reason_is_flagged` | 无栈引用落 `ProfileQualityDimension::Completeness`（`quality.rs:775`）并计入**官方第五项「数据不完整」**；悬空栈引用为 High；头部计数与帧数漂移被抓；截断未记原因即红（`Stack::reason_is_recorded`） |
| 权重异常 | `non_finite_and_negative_weights_are_rejected_explicitly`、`undeclared_weight_is_counted_as_invalid_not_as_zero`、`mixed_weight_semantics_are_reported_as_unsummable_groups` | NaN / 负值显式拒绝；未声明权重记为**无效**而不是 0；跨语义混聚时报为「不可相加分组」而不是先加再算 |
| 符号与归属 | `unresolved_symbols_are_counted_at_frame_granularity` | 未解析符号按帧粒度计数，并按 `SymbolizationQuality` / `ThreadAttribution` 维度落位（`quality.rs:945/962`） |
| 元规则 | `healthy_profile_produces_no_findings_in_the_four_categories`、`same_input_yields_byte_identical_findings`、`only_mappable_dimensions_become_quality_assessments`、`assessment_time_is_derived_from_data_not_from_a_clock`、`every_category_names_one_dimension` | 干净输入必须出空结论（防空跑）；两次运行逐字节相同；**只记录观测值，不打分**（`profile.rs:1554` 口径）；结论时间来自数据而非墙钟，否则归档不可复现 |

## 4. 测试数据版本

正例 GD-P12（healthy 臂）+ GD-P13；异常臂来自 `poc/poc-05-profile/fixtures/handcrafted/hc-01~hc-05` 与 `tests/golden/profile/GD-P12.yaml` 里声明的截断/无栈形态，以及 `tests/fixtures/profile/*/meta.yaml` 的采样声明。质量结论中的条数一律与 `INDEX.csv` 的 `expected_summary`（17 / 385 / 50）对账，不与解析器自身输出对账。

**Mock/合成数据的角色（§16.3 第 4 条）**：`tests/quality_profile.rs` 用 `Input::new(...)` 的 builder（`with_sampling_loss` 等）装配观测件，这是**必要的**——丢样声明在真实 collapsed 里根本不存在（`SamplingLoss` 载体来自 JFR/`meta.yaml`），构造的是「载体」而不是「结论」：每条 finding 的期望计数与严重度都是先写在用例里的独立断言，不用被测函数的返回值反推。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-analysis-cpu --all-features`。质量四维的判定与机器无关（纯函数、无时钟、无 IO），因此不存在跨机不可复现的测量项。

## 6. 性能数据

同轮日志：`tests/quality_profile.rs` 20 用例合计 **0.00 s**。四维探测器都是单趟 `Observations` 累加 + 常量条 finding 生成，复杂度随样本数线性、与键基数无关。**探测器本身没有独立的规模实测档**：`tests/resource_budget.rs`（`#[ignore]`）测的是聚合与键预算，POC-10 报告 **§10.4 / §11** 给的是聚合规模与节点内存读数（1 000 键 × 100 000 样本 → RSS 980 MB；≈1 146 B/节点），两者都**不是**质量探测器的耗时。因此本包只站得住「单趟累加、与键基数无关」这条结构性论断，不声称绝对开销数字（⇒ 清单偏差 **D-66**）。

## 7. 已知限制

1. **不打分、不给健康度**：`QualitySummary` 只承载观测值与原因（domain `:1554` 的注释口径）。「这份 Profile 能不能用来做结论」由调用方按 finding 的严重度与 `confidence_limit` 判定，本包不提供单一分数（避免把口径分歧藏进一个数字）。
2. **八个维度里只落六个**：`EnvironmentCompleteness` 需环境元数据（JFR 才有），collapsed 路径上恒为「无声明」；`Unknown` 是 `#[serde(other)]` 的兜底位。`only_mappable_dimensions_become_quality_assessments` 明确禁止把不可映射类别伪造成评估项。
3. **丢样只有「声明值」可检**：真实丢样需要采集器自报或跨源比对（JFR `jdk.MissingSample` 一类），本轮没有该事件通道 ⇒ 未声明即出 finding，但不等于「丢了」。
4. 权重异常的「超 u64 / 极小浮点」面由 fuzz 语料覆盖形状（⇒ `P4-Fuzz-基线.md` §3.1 的 `08-weight-bounds`），但 fuzz 预言机只抓崩溃，数值语义仍由本节用例负责。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。官方五项全部有归属：四维探测器 +「数据不完整」作为 `Completeness` 维度标签落在栈缺失子项上（不是第六个探测器，这一点在 §3 表里写清以免误读）。判定关键在 §16.3 第 5/7/8 条：干净输入必须出空结论、异常输入逐类可见且严重度分级（不只验正常路径）；每条 finding 都能回指到具体观测计数并与 `INDEX.csv` 的 `expected_summary` 对账（可追溯）；维度标签与定级直接复用 domain 的 `ProfileQualityDimension`，故「关键语义与领域规范不一致」在本包上无从发生。
