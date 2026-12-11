# JPA-P2 首轮交付物清单（M2 判定）

依据 `JPA-09-005` §4.3（P2 目标 / 关键约束 / 交付物 / 出口条件）与 §6（里程碑判定标准）；证据闸门 `JPA-09-002` §16.1/§16.2/§16.3。判定用语取自 `JPA-09-001` §16.5（PASS / PASS_WITH_LIMITATIONS / WARNING / BLOCK / INCONCLUSIVE / NOT_COMPARABLE）。

## 1. 交付基线

| 项 | 值 | 证据 |
|---|---|---|
| 版本锚点 | `0.3.0`（`Cargo.toml` `[workspace.package] version`） | 与 `JPA-09-005` §4.3 标题「M2 / 0.3.0」一致 |
| 门禁轮 | **两轮**（偏差 D-15）：定稿轮 `20261129T153953Z`（15 步全跑，含 POC-07 实跑）+ 增补轮 `20261130T010659Z`（D-10 关闭后重跑，`--no-poc` 故 `10/11/12-poc-run` 与 `14-console-sync` 记 SKIPPED）；两轮结论均 **PASS**，`13-baseline=SKIPPED`（需 `--baseline`） | 两轮 `summary.txt` |
| Git | **HEAD `c6b74785d2e6eb9838961e761d5f56321cf6a795`（main）**——P2 的全部交付代码已含于该提交（`git ls-tree -r HEAD` 可见 550 个路径，含 `crates/storage/src` 34 个文件），因此**本节原有的「HEAD `7b52afaf` + 未提交变更 263→360 个」已不再描述当前交付态**：那个持续增长的计数是 R-30 的症状，现已随提交闭环（⇒ **R-30 关闭**）。P3 Stage A 的工作区改动是**另一批**变更，其计数唯一权威在 `JPA-P3-首轮交付物清单.md` §1，不回填到本文 | `git rev-parse HEAD` + `git show --stat c6b7478` + P3 清单 §1 |
| 工具链 | rustc 1.99.1 / cargo 1.99.1 / clippy 0.1.99，`--offline` | 同上 |
| 测试总量 | 最终交付态 **1 144 passed / 0 failed**（55 个测试目标各自 `test result: ok`，exit 0；另有 **3 项 `ignored`**——`app-cli/tests/perf_baseline.rs` 的 `cli_end_to_end_latency_matches_the_recorded_baseline` 与 `kernel/tests/bench_types.rs` 的 `kernel_type_operations_are_measured_and_written_to_csv` 带 `#[ignore]`、由 `scripts/baseline.sh` 以 `-- --ignored` 显式调用（不计入常规轮）；第三项是 `crates/kernel/src/procres.rs:231` 的 ` ```ignore ` doctest，属有意不执行的示例代码，**不由任何脚本调用**，**上一版此处写的「ignored 0」是错的**）：增补门禁轮 1 140 → 补全 JPA-02-012 §24.2 溯源字段 +3（`jpa-domain` 库内 179→181、`tests/serde_contract.rs` 13→14）→ WP-P2-011 部分交付修复 +1（`tests/limits.rs` 16→17）；定稿轮为 1 123 passed / 54 目标，+17 的用例名集合差集分解见 `POST-DOCS-VERIFY.txt` §3 | `20261130T010659Z/04-test.log` + `POST-DOCS-VERIFY.txt` §8 |
| Clippy | `--workspace --all-targets --all-features -- -D warnings` 零告警 | `03-clippy.log` |
| 新建 crate | `jpa-storage`、`jpa-data-format`、`jpa-data-access`、`jpa-query`（§4.3 要求的四个）+ 充实 `jpa-domain` | `architecture_guard::the_nine_planned_crates_are_all_present`（断言 13 个规划 crate 全部存在） |
| 成员清单 | app-cli app-desktop application audit contracts data-access data-format domain kernel query security storage task（14 个） | `summary.txt` |

**口径更正**：上一版本行写的是「`test .. ok` 计 1177 条」，该数字在两轮 `04-test.log` 里对不上任一口径（`grep -cE '^test [^ ].* ok$'` = 1 123 / 1 140，`grep -c '^test result: ok'` = 54 / 55），属无法取证的残留数字，已删除并改以可复现的两个口径重述（上述两个口径均取自己存在 `04-test.log` 的门禁轮；§24.2 补全后的复验轮同口径为 1 143 / 55（`POST-DOCS-VERIFY-24_2-test.log`），WP-P2-011 修复后为 1 144 / 55（`POST-DOCS-VERIFY-LIMITS-test.log`））。

## 2. 工作包完成一览

13 个 P2 工作包 + POC-07 全部 `DONE`；验收判定见各包 README（`docs/reports/acceptance/WP-P2-0nn/`）。

| WP | 名称 | 验收 | 主要证据 |
|---|---|---|---|
| 001 | JVM 与运行环境模型 | ACCEPTED | `jpa-domain` 181 + 基数/契约 + `entity_store` 14（P2 轮口径；**P4 WP-P4-001/002 本轮增 3 例→17**，见 `JPA-P4-首轮交付物清单` §1） |
| 002 | 线程与类模型 | ACCEPTED | `wp_p2_002_thread_class_method_roundtrip_through_sqlite` |
| 003 | 事件与时间模型 | ACCEPTED | `wp_p2_003_unified_event_keeps_the_four_times_separate` |
| 004 | Profile 基础模型 | ACCEPTED | `wp_p2_004_profile_objects_roundtrip` |
| 005 | Trace/Span 基础模型 | ACCEPTED | `ParentState`/`SpanLink`/`SpanContext` 契约 + 落库 |
| 006 | Finding/Evidence 模型 | ACCEPTED | §8.5 八定位形式 + §15.3 十一项 + §21.5 无聚合分数 + §24.2 记录级溯源五字段（收尾补，见 D-16） |
| 007 | SQLite 元数据存储 | ACCEPTED | 54 表 / 迁移 / 事务 / 备份 / 恢复，`jpa-storage` 199 + 4 个集成目标 |
| 008 | 原始文件管理 | ACCEPTED | `tests/raw_immutable.rs` 7 项（DoD-3）+ `raw` 20 单测 |
| 009 | 列式事件存储 | ACCEPTED（带限制） | `columnar` 31 + `columnar_roundtrip` 8 + `columnar_backend` 8 |
| 010 | 数据集与生命周期 | ACCEPTED | `wp_p2_010` 11 + 生命周期 46 单测 |
| 011 | 统一查询服务 | ACCEPTED | `jpa-query` 32 + `limits` 17（含收尾新增 `a_deadline_hit_after_a_completed_fetch_still_delivers_that_page`，见 D-17） |
| 012 | 数据质量框架 | ACCEPTED | `jpa09_002_items_all_map` + `import_pipeline` 16 |
| 013 | 关联基础设施 | ACCEPTED | `correlation` 12 + `cross_source` 16 |
| POC-07 | 存储选型 | **PASS_WITH_LIMITATIONS** | `poc/reports/POC-07-实验报告.md` §9.5 |

台账：`docs/reports/JPA-P1-工作包台账.csv`（27 行数据 = 11 P1 + 3 POC + 13 P2，P2 全部 `DONE / ACCEPTED`）。

## 3. 出口条件（DoD）逐条判定

### DoD-1 「至少导入 JFR、GC Log、Thread Dump 三类真实测试数据，元数据、解析结果、来源信息统一保存」——**满足**

- 三类真实夹具：`tests/fixtures/jfr/GD-001-*/raw/recording.jfr`（651 633 B / 18 666 事件）、`tests/fixtures/gclog/GD-002-*/raw/gc.log`（38 403 B / 327 行）、`tests/fixtures/threeadump…`（正确路径 `tests/fixtures/threaddump/GD-003-*/raw/thread-dump.txt`，24 346 B / 44 线程），全部在 `tests/fixtures/INDEX.csv` 登记为 `VERIFIED / COLLECTED` 并带 sha256。
- 端到端证据 `crates/application/tests/import_e2e.rs`（7 项全绿）：`one_import_lands_registration_parse_metadata_and_records`（**来源登记 + 解析元数据 + 事件行 + 定位行四表同批落库**）、`the_jfr_fixture_lands_chunk_metadata_and_degrades_explicitly`（JFR 只到 chunk 级，事件解码显式降级为 `external-tool`，不静默）、`the_synthetic_fixture_lands_exactly_the_expected_shape`、`importing_leaves_the_registered_raw_bytes_untouched`、`the_fixture_files_still_satisfy_the_index_expected_summary`、`the_carrier_classification_matches_what_the_pipeline_actually_did`、`a_row_returned_by_a_query_walks_back_to_the_exact_bytes`。
- 路由证据：`fixtures_real::registry_routes_each_real_file_to_its_own_parser`（三类文件各走自己的解析器，不共用兜底解析器）、`gd00{1,2,3}_*` 逐源满足 INDEX 声明的期望子句、`fixture_files_match_their_declared_size_and_digest`（夹具被改动即红）。

### DoD-2 「跨数据源基于时间和上下文的初步查询可用，结果可追溯原始文件」——**满足**

`crates/query/tests/cross_source.rs`（16 项）：三源同窗查询按数据集分离（`each_dataset_gets_only_its_own_events_in_the_shared_window`），每条结果可回溯（`every_row_traces_back_to_the_record_it_came_from`、`the_byte_range_locator_points_back_through_the_event_index_too`），**派生行如实计入不可追溯而非宣称成功**（`derived_rows_are_counted_as_untraceable_instead_of_claiming_success`），汇总行与计数器自洽（`the_summary_line_agrees_with_the_traceability_counters`）。上下文维度（身份/线程/来源关联 + 置信度）见 WP-P2-013，且时间重叠不得升格为因果。

### DoD-3 「原始文件不可被解析结果覆盖（测试证明）」——**满足**

`crates/storage/tests/raw_immutable.rs` 7 项：解析写入前后 raw 字节与指纹不变、直接覆写与截断被拒、只读位真实生效、同名重导入产生新版本、同内容去重、删除需证据链为空、软链路径拒绝交付字节。SHA-256 指纹与 §17.2 完整性状态判定另有 20 项单测。

### DoD-4 「大规模事件写入 / 查询达到 POC-07 确立的基准门槛」——**PASS_WITH_LIMITATIONS（未全项满足）**

- 门槛定义：`JPA-09-005` §4.3 经 ADR-004 固化 —— 写入吞吐 ≥ 基线 ×0.7、查询 p95 ≤ 基线 ×1.3；基线为 POC-07 S0（100 万事件，正序中位数）。
- 最终门禁轮逐条复验见 `poc/reports/POC-07-实验报告.md` §9.5：**A/B 两臂 14 项中 13 项通过**。
- **未过项**：`B-hybrid / concurrent-read` 中位 **202.56 ms**（min 150.09 / max 241.29）> 门槛 **181.91 ms**；基线三轮四个观测值 125.73~139.93 ms 与本轮区间**不重叠**，因此不能按尾部噪声放过，也不能在没有 git 归因（改动未提交）的情况下宣布已定位回归。已登记 **R-28**，要求 `JPA-08-006` 阶段以 ≥20 样本 + 绑核复测后决定「复测通过」或「修订门槛」。
- 另有两项不利事实必须同时记录：(1) 门禁的 `12-poc-07` 只校验结果正确性，**不编码 §9.2 性能门槛**（退出码 0 ≠ DoD-4 通过），登记 D-11；(2) 产品列式格式 v1 **未实装 PoC B 臂使用的字典编码**，故 PoC 数字不能直接当作产品性能，登记 D-13。

### DoD-5 「数据契约具备版本管理，Domain 不依赖任何存储实现」——**满足**

- 两个版本号分离且互不冒充：表结构版本 `SUPPORTED_SCHEMA_VERSION = 1`（SQLite 迁移用，拒绝降级）与对象契约版本 `jpa_domain::SCHEMA_VERSION = "1.0.0"`（`VersionInfo{component, raw, …}`）；`assessment_carries_schema_version`、`fresh_database_is_created_at_supported_version_with_every_declared_table`、`database_from_a_newer_program_is_refused_not_downgraded`。
- Domain 零存储依赖由架构守护**四禁边**机器强制：`domain_and_kernel_stay_free_of_infrastructure_and_ui`、`p2_infrastructure_crates_stay_below_the_application_layer`、`parser_and_analysis_crates_may_not_reach_the_entry_points`、`the_internal_dependency_graph_is_acyclic`（`crates/application/tests/architecture_guard.rs`，8 项全绿）；落库统一走 `data-access::entity_store`，且 `domain_objects_own_a_real_persistence_channel` 防止「禁边把落库通道一起禁掉」的空转。

## 4. 三条关键约束逐条判定

| §4.3 约束 | 判定 | 依据 |
|---|---|---|
| WP-P2-004/005/006 只建模型与契约，不实现分析算法 | **满足** | 三包无火焰图/支配树/根因算法；分析层 crate（`kernel` 之外的 analysis）未引入；`Finding` 甚至**未**为凑列新增 `root_cause` 字段 |
| SQLite 不承担高频原始事件唯一存储 | **满足（本轮关闭 D-10）** | 写路径已实装：`data-access/src/columnar_export.rs`（`ColumnarExporter`：预演→两阶段登记→分块写 part→回读逐行对账→提交新版本）+ `data-access/src/lifecycle_service.rs::archive_to_columnar`（ADR-004 N3 归档即转列式）。端到端证据：`imported_events_get_a_columnar_copy_that_reconciles_row_by_row`（真实导入产生的 **17 296** 行 `event_record` → **9** 个 part → 逐行摘要两侧相等 → `event_type=GC_EVENT` 谓词下推列式与关系层同数 402 → 批次 `COMMITTED` → 二次导出可重建）；分支证据：`crates/data-access/tests/columnar_export.rs` 9 用例。**口径声明**：按 ADR-004 D1/N2，列式是「按需产物（导出 / 归档 / 大窗口扫描）」而不是导入的同步落点，因此本轮**不做**导入流水线内的同步列式写入分支——那是 ADR-004 明确排除的路径，不是未完成项 |
| 跨源关联必须带关联方法 + 置信度，时间重叠不得直接认定因果 | **满足** | `asserting_causation_always_fails_consistency`、`overlap_alone_yields_coincidence_and_can_never_be_recorded_as_causation`、`a_temporal_correlation_with_an_unsound_time_basis_cannot_be_persisted`、`the_confidence_ceiling_is_monotonic_in_evidence_strength` |

## 5. 交付物核对（§4.3 列出的五项）

| 交付物 | 状态 | 位置 |
|---|---|---|
| 统一领域模型 v1（含 Schema Version） | 已交付 | `crates/domain`（179 单测 + 19 基数守护 + 13 serde 契约） |
| 分层存储实现 | 已交付（写侧已接入，D-10 关闭） | `crates/storage`（raw / sqlite / columnar / index / cache / lifecycle）+ 写路径调用方 `crates/data-access/src/{columnar_export,lifecycle_service}.rs` |
| 查询服务 | 已交付 | `crates/query`（11 类查询 + 6 维下推 + 6 维限制 + 可取消） |
| 数据质量报告框架 | 已交付 | `domain::quality` + `query::quality` + 导入侧产生 |
| 多源测试数据导入验证 | 已交付 | `tests/fixtures/`（GD-001/002/003 真实 + GD-P20/P21 合成）+ `import_e2e` |

## 6. 偏差与差异登记

| ID | 偏差 | 处置 |
|---|---|---|
| D-1 | M1 产物版本仍是 `0.2.0`，本轮代码已 `0.3.0` | M1 判定在 0.3.0 基线上回补确认（见 `JPA-P1-收口与M1判定.md` §5） |
| D-2 | 计划 §0 写「实作 40 表」，实际按 `JPA-07-005` §25.2 实作 **54 表**（43 领域 + 11 基础设施） | 以规范原文为准，`assert_eq!(ALL_TABLES, 54)` 已是单测 |
| D-3 | `arrow` / `parquet` 离线不可得，POC-07 该两臂 `NOT_COMPARABLE` | 保留 `ColumnarStore` 替换点；登记 R-22 |
| D-4 | `JPA-07-005` §20.1 规划 `storage-core`/`storage-sqlite`/`storage-columnar` 等**多个 crate**，本轮实作为单一 `jpa-storage` 下的同名模块族 | 模块边界与规范一一对应，对外只暴露不透明句柄 `Storage`；拆分留待 P3（避免 12 crate 的编译与版本开销） |
| D-5 | `JPA-02-012` §24 以字符串表述实体标识，本实现用 newtype 类型化 ID | 落库统一 `to_string()`，类型仅用于编译期防串用 |
| D-6 | `DeploymentUnit`/`RuntimeConfiguration`/`JdkDistribution`/`JvmImplementation`/`EnvironmentSnapshot` 在 §25.2 表清单中无对应表，`runtime_environment` 表列与 `JPA-02-002` 领域切分不同源 | 这些对象随宿主 `metadata_json` 无损落库可读回，**不为其虚构表结构**（WP-P2-001 README §7） |
| D-7 | WP-P2-011 要求「来源查询」，但 §12.3 只定义六类谓词、§12.2 十一类 `QueryKind` 亦无对应项 | 加第 7 类谓词会破坏基数守护 → 经 `extra_filters(source_id)` + `cross_source_window` + `locate_event` 满足功能，登记为**规范内部冲突** |
| D-8 | WP-P2-003 清单用 **Source Time**，`JPA-02-011` 用 **Ingestion Time**，二者非同一概念 | 模型同时保留并用 `TimeOriginKind`（`OriginalEventTime` / `CollectorGenerated` / `PlatformReceived` / `Normalized` / `UserProvided`）显式区分出处 |
| D-9 | 质量问题四类（Duplicate / Invalid Unit / Incomplete / Corrupted）出自 `JPA-09-002`，不在 `JPA-02-012` §21.3 十一类内 | 取并集 16 变体并显式标注扩展来源（`union_coverage_keeps_both_sources_and_marks_extensions`） |
| **D-10** | **已关闭（本轮）**：原偏差为「列式写路径未接入」（读路径已接），违反 §4.3 第二条约束的完整语义 | 已实装 `ColumnarExporter` + `LifecycleService::archive_to_columnar`，并取得真实数据的逐行对账证据（见 §4 第二行与 WP-P2-009/010 README）。关闭过程中发现并修掉两个真缺陷：（1）关系层物化 NULL 键而列式读侧不写回 NULL，不归一会让**任何含 NULL 的行**对账失败（`null_and_absent_mean_the_same_row`）；（2）`mark_ingested` 的提交点语义会把 `PARTIAL` 数据集抬成 `READY`，而导出不是新的完整性判定（`completing_a_commit_does_not_upgrade_a_partial_dataset`、`imported_events_get_a_columnar_copy_...` 的 `record.state == imported.state` 断言）。**仍留的边界**：列式入口只到 data-access 层，面向用户的 CLI/桌面命令属 P4 形态层；`.col` 只有本工具能读（R-25） |
| **D-11** | 门禁 `12-poc-07` 的 `ok` 字段只表示结果正确性，**不编码 §9.2 性能门槛**，故「退出码 0」不等于 DoD-4 通过 | 门槛比对目前依赖报告层人工判定；后续应把 §9.2 门槛表写入 `poc/poc-07-storage/src/report.rs` 让门禁直接判红 |
| D-12 | 载体线程 `carrier_thread` 未提升为列，按载体过滤不走谓词下推 | 随 `metadata_json` 落库可读；P3 若虚拟线程分析需要则补列 |
| D-13 | PoC B 臂的 method 列使用字典编码 + 位图，产品列式格式 v1 未实装字典编码 | PoC 的 method/thread 场景数字不可外推到产品实现；已在 WP-P2-009 §6/§7 披露 |
| D-14 | 门禁 `13-baseline` 在本轮 `SKIPPED`（需显式 `--baseline`） | 基线数值已归档 `docs/reports/baseline/`，性能复验走 `--baseline` 单独触发 |
| **D-15** | 计划 §11 与 §14 第 10 步要求「先完成**全部**代码改动 → **唯一一次**最终门禁轮（含 POC-07 实跑）并归档 → 之后只写文档」，实际归档了**两轮**：定稿轮 `20261129T153953Z` 之后又跑了一次增补轮 `20261130T010659Z` | 成因不是疏忽而是 D-10 的关闭本身属于**代码改动**（新增 `data-access/src/columnar_export.rs`、改 `data-access/src/lifecycle_service.rs`、`crates/storage/src/lifecycle/recovery.rs` 的完整性判定、补 `crash_recovery.rs` 第 9 个用例）：若不重跑门禁，文档里所有「测试通过」计数就失去原始输出支撑。按「宁可重跑也不写无证据的数字」处理，并把第二轮限定为**只跑静态检查与测试、不跑选型实验**——`--no-poc` 使 `10/11/12-poc-run` 与 `14-console-sync` 记为 `SKIPPED(--no-poc)`（见该轮 `summary.txt`），故 POC-07 的性能数字**唯一来源仍是定稿轮**，`poc/reports/data/` 未被覆盖（mtime 复核见 `POST-DOCS-VERIFY.txt` §4）。可核查性：两轮 `summary.txt` + `index.md` 全部归档；正文测试计数一律引自增补轮 `04-test.log`（行号与口径取证见 §9.1），定稿轮的 1 123 只用于差异说明。**遗留改进项**：后续阶段应把「写路径与调用方接线」排在唯一门禁轮之前，避免再次需要两轮 |
| **D-16** | 门禁轮之后仍发生了一次**代码改动**：完成审计用字段名逐个 grep 时发现计划 §0 承诺的 JPA-02-012 §24.2 溯源五字段（`asset_id` / `raw_record_id` / `parser_version` / `transformation_version` / `parent_references`）在 `ProvenanceExt` 里不存在，只补了 §8.6 证据链字段 | 按原文补齐五字段 + `source_id()` 访问器 + `record_traceability_is_complete()` + `push_parent()` 去重，新增 3 个用例（两个单元 + 一个 serde 契约守护，含「只含 `base` 的历史 JSON 仍可读回」的向后兼容断言）；随后重跑 `fmt` / `clippy -D warnings` / 全库测试并追加到 `POST-DOCS-VERIFY.txt` §8（**1 143 passed / 0 failed、clippy exit 0、fmt exit 0**；poc workspace 不依赖 `jpa-domain`，故 56 passed 结论不受影响）。这条同时说明：D-15 的「两轮」实际是「两轮门禁 + 一轮定向复验」，纪律偏差的根因是**审计发现真缺口**而不是流程松散 |
| **D-17** | 归档的复验输出**没有覆盖最终代码状态**：完成审计比对 mtime 时发现 `crates/domain/src/finding.rs` 与 `crates/domain/tests/serde_contract.rs` 的修改时间（09:52:57/58）**晚于** `POST-DOCS-VERIFY-24_2-{test,clippy}.log` 的归档时间（09:51:46）约 71 秒——即「1 143」那次的原始输出是在最后两处代码改动之前产生的 | 不以过期日志交付：在当前工作树重跑 fmt / clippy / 全库测试（`--no-fail-fast`）。重跑**暴露了一个真缺陷**而不是抖动：`QueryService::drain()` 的 `admit_records` 失败分支会丢弃刚刚取回的那一页（该方法先查时间/取消再算配额，所以「页已取回、记账时才发现超时」正落在这条分支），失败原文 `已完成 2 次往返却交付 1 行`。已修：按命中类型分流，只有 `Records` 命中才留空，其余命中交付钳在剩余额度内的行并同步记账（新增 `Budget::account_records`）；同时修掉同族的 `has_more` 漏报（首轮即撞截止时返回从未被存储回答过的 `false`）。用例侧把依赖墙钟的「一定非空」断言换成结构不变式 `rows.len() == round_trips`，并新增确定性用例 `a_deadline_hit_after_a_completed_fetch_still_delivers_that_page`。复验：fmt exit 0、clippy exit 0（0 error）、全库 **1 144 passed / 0 failed / 55 目标**、poc workspace **56 passed**，原始输出归档 `docs/reports/evidence/POST-DOCS-VERIFY-LIMITS-{test,clippy,poc-test}.log`；取证见 `POST-DOCS-VERIFY.txt` §9。**流程结论**：mtime 应作为归档的一部分记录（后续门禁轮应在 `summary.txt` 内落「最后改动时间 ≤ 归档开始时间」的自检行，见 §8 改进项） |
| **D-18** | 计划 §13 预估「新增 Rust 约 11 000~15 000 行」，实测**四个新 crate 合计 58 454 行** + `crates/domain` 由 HEAD 的 16 行增至 14 470 行（净增 14 454）= **72 908 行**，另有 `poc/poc-07-storage` 12 025 行不计入产品代码 —— 约为预估上限的 **4.9 倍** | 口径与取证：`find crates/<c> -name '*.rs'` 后 `wc -l`（storage 22 129 / data-format 17 931 / data-access 10 372 / query 8 022）；`git ls-tree -r HEAD crates/domain` 显示 P1 末 domain 只有 16 行骨架。成因：① 每个 WP 都带「正例 + 负例 + 契约/基数守护」三类用例，负例体量与实现同量级（列式的 CRC/截断/位翻转、导入器的降级与不静默）；② 自研列式格式需要完整的编解码 + manifest + compaction（预估隐含「可复用 Arrow」这一被 §0 无网约束否决的前提）；③ 计划 §10/§11 的三类真实数据端到端与损坏/截断负例是明文要求，预估未涵盖其测试代码。与预估同口径（含注释与测试）。**后果不是返工而是维护面**：R-26 三平台矩阵与 P3 fuzz 需覆盖的代码面比预估大 4~5 倍，已体现在 §8 第 4 项与 R-26 的复验窗口要求上 |

## 7. M2 判定

`JPA-09-005` §6：里程碑达成 = 该阶段全部 P0 优先级 WP 达到 ACCEPTED，**且 DoD 全项满足**，且证据归档。

| 判据 | 结论 |
|---|---|
| 全部 P2 工作包 ACCEPTED | ✓ 13/13（台账 `Acceptance = ACCEPTED`；优先级列是执行序标记，本轮无任何 WP 以「非 P0」为由免验收） |
| 证据归档 | ✓ `docs/reports/evidence/20261129T153953Z/`（15 份原始输出 + index.md）+ 13 份 WP README（八节齐备）+ 4 份 WP-P1 补全 README |
| DoD 全项满足 | ✗ **DoD-1/2/3/5 满足，DoD-4 = PASS_WITH_LIMITATIONS（一项超门槛）** |

**M2 判定：有条件达成（M2-CONDITIONAL），不宣布 M2 完全达成。**

- 按 §6 字面（DoD 全项满足）本次不满足，因此**不给出「M2 达成」结论**，也不修改 §4.3 的版本出口。
- 解除条件（二选一，须留证据）：(a) R-28 复测（≥20 样本、绑核、同机同参数）后 `B concurrent-read` p95 ≤ 181.91 ms；(b) 以新的 ADR 修订 §9.2 门槛并给出理由（须同步 POC-07 报告与 ADR-004）。
- 若选 (b) 需警惕的偏差：门槛一旦下调就可能变成「为通过而调参」，因此修订理由必须绑定「产品格式 v1 与 PoC B 臂编码不同（D-13）」这一可验证事实，而非仅凭一轮实测漂移。
- **不构成 M2 阻断的项**（判定为限制而非缺陷）：D-3/D-6/D-7/D-8/D-9 属规范口径差异或离线约束，已在各 WP README 与本文登记，且实现侧未伪造能力。
- **已关闭的实质缺口**：D-10（列式写路径）本轮已实装并取证，因此 §4.3「SQLite 不承担高频原始事件唯一存储」不再只是读路径半边。**当前唯一未过项是 R-28**（DoD-4 的 B `concurrent-read` 超门槛）；任何「P2 已完成分层存储」的表述现在可以成立，但应同时引用 §7 的 M2-CONDITIONAL 与 R-28。

> **（2026-12-01 更新）**本节的唯一未过项 **R-28 已在 P3 Stage A 关闭**（单臂隔离 24 样本复测 p95 141.28 ms ≤ 门槛），M2 因此**转达成（带限制）**——判定过程与限制清单见新增的 **§10**。本节原文按 §9.2 的冻结规则**保留不改写**，以免历史判定被事后修改。

## 8. P3 入口条件与待办

`JPA-09-005` §4.4 入口：M2 达成 + POC-01/02/03/06/07/08/11/15 全部通过 + Golden Dataset 覆盖 10 个 MVP 验收场景（`JPA-09-001` §19.3）。

| 入口项 | 当前状态 |
|---|---|
| M2 | ~~有条件达成（本文 §7），需先解除 R-28~~ → **已转达成（带限制）**，R-28 已关闭，见 §10 |
| POC-01 / 02 / 06 / 07 | 已完成（POC-07 = PASS_WITH_LIMITATIONS） |
| **POC-03**（JFR 事件解码） | ~~未做~~ → **已完成 = CONDITIONAL**（`poc/poc-03-jfr`，自研 record 解码 + 四层交叉验证，§6.5 六条 5 PASS + 1 NOT_RUN；结论落 **ADR-005**） |
| **POC-08 / 11 / 15** | ~~未做~~ → **已完成**：POC-08 **PASS**（S0~S4、§11.4 六条全过）、POC-11 **PASS**（§14.4 五条全过，死锁必须输出环证据已以断言落代码）、POC-15 **PASS**（§18.5 五条全过，仅四页/四项技术，结论落 **ADR-006**） |
| Golden Dataset 10 场景 | 现仅 GD-001/002/003 三类 + GD-P20/P21 合成；INDEX.csv 中 GD-P10~P19 十行为 `PLANNED`；**GD-S01~S10 属 Stage B-2**（`MvpWorkload.java` 十 mode + `collect-scenarios.sh`） |

P3 开工前必须完成的 P2 收尾（按优先级，共六项；**本轮逐项转状态，原始口径不变**）：

1. **列式导出的产品入口（D-10 已关闭后的收尾）**：写路径与对账已在 data-access 层成立，缺的是面向用户的触发面——CLI / 桌面的 `export` 与归档动作接入、自动触发策略（数据量阈值 / 窗口大小）、以及导出产物进入 §17.2 定期校验的调度。 → **本轮关闭方式：移交 Stage B 的 CLI `data` 命令组**（P3 计划 §「WP-P3-001/002 交付面」）；本项不再是 P2 待办，但能力仍未交付，故不得写成已完成。
2. **R-28 复测**：B concurrent-read ≥20 样本复测，据此把 DoD-4 转为 PASS 或修订门槛（D-11 一并修复，让门禁直接判门槛）。 → **已完成（P3 Stage A-1）**：`poc/poc-07-storage` 已加 `--samples` / `--arm-order`，单臂隔离 24 样本 p95 **141.28 ms ≤ 门槛 181.91 ms**（p50 127.01，对基线中位偏差 +0.9%）⇒ **DoD-4 转 PASS**（详见 `POC-07-实验报告.md` §9.6）；反序控制两轮方向不一致 ⇒ **§9.2 门槛表一字未改**，未走 ADR 修订路径（M2 的第二个解除条件未启用）。D-11 同时关闭：门槛比对已写进 `report.rs`，超门槛退出码 3，且本轮已**实际观察到门禁因此判红**（见 §10 第 3 条）。
3. **D-12/D-13 编码补齐评估**：决定是否在产品格式 v2 引入字典编码（若引入必须 bump `FORMAT_VERSION` 并走不兼容演进路径）。 → **未关闭，转 P3 决策点**：本轮无新证据，不假装已评；与 R-25（自研列式与 Parquet 语义差异）同批处置。
4. **三平台矩阵（R-26，T0）**：存储/生命周期/资源相关结论目前全部来自 macOS arm64 实测。 → **按 P3 计划 §0 的关闭口径了结本待办项**：本机**无 Linux 实机、无可用 Docker daemon** ⇒ R-26 本轮只做**交叉编译门**（`cargo check` / `clippy --target x86_64-unknown-linux-gnu` 与 `-linux-musl`），运行时结论一律记**环境受限未完成**，**不宣布 R-26 收窄**。即：本待办项关闭，但风险仍开放且仍属 T0。

   > **P3 Stage B 更正（⇒ `JPA-P3-首轮交付物清单.md` §5 D-44 / 风险 R-40）**：上面那句「R-26 本轮只做交叉编译门（`--target x86_64-unknown-linux-gnu` 与 `-linux-musl`）」是**不成立的记录**——本机 `rustup target list --installed` 没有任何 linux target，离线也不可 `rustup target add`，实测 `cargo check --offline -p jpa-kernel --target x86_64-unknown-linux-gnu` 退码 **101 / E0463**，而 `scripts/quality-gate.sh` 里从未有过该步骤。本轮**实际取得**的只有 `x86_64-apple-darwin` 上的 `--workspace --all-targets` 全绿（17 个自有 crate，属同 OS 跨 arch）；`x86_64-pc-windows-msvc` 在 `libsqlite3-sys` 的 build script（自带 `sqlite3.c`，需目标平台 C 工具链）处失败 ⇒ 本清单 §10 与 `POST-DOCS-VERIFY.txt` §6 记的「Windows 单 crate check 曾通过」**不覆盖 workspace 级**。待办项仍维持关闭（本轮不再投入），但关闭理由更正为「环境不具备，只做得了同 OS 跨 arch」；R-26 继续开放、仍属 T0，**不宣布收窄**。原始输出：`docs/reports/evidence/POST-DOCS-VERIFY-P3B7-CROSSCHECK.txt`。
5. **落一个含全部 P2 改动的提交（R-30）** → **已完成**：HEAD `c6b7478`（见 §1 Git 行）；该提交含四个新 crate 与 domain 的全部交付代码，因此 P2 证据轮对应代码状态可由 hash 复原。**但需诚实标注边界**：定稿轮 `20261129T153953Z` 与增补轮 `20261130T010659Z` 跑在**提交之前**，所以那两轮日志本身仍不对应 c6b7478 这一快照；R-30 的根治靠「以后每个里程碑先归档后提交」的流程（O5）而不靠事后补提交。
6. **门禁轮加入「证据时效」自检（D-17）** → **已完成**：`summary.txt` 现在落 `latest_code_mtime` / `archive_started` / `src_digest`（轮首与轮尾各算一次）三行，并区分 `EVIDENCE_STALE`（mtime 晚于归档开始）与 `EVIDENCE_MUTATED_DURING_RUN`（轮内内容哈希变了），**内容哈希优先于 mtime**（见 §9.2 的冻结规则）。

## 9. 证据索引

- 门禁原始输出（本轮增补轮）：`docs/reports/evidence/20261130T010659Z/`（`summary.txt`、`01-fmt` … `15-redact-scan`、`index.md`）——结论 **PASS**，主 workspace `04-test` **1 140 passed / 0 failed**，PoC `08-poc-test` **56 passed**，未提交路径 **340** 个（HEAD 仍为 `7b52afaf`）
- 门禁原始输出（含 PoC 实跑的定稿轮）：`docs/reports/evidence/20261129T153953Z/`（含 `10-poc-02.log`、`11-poc-06.log`、`12-poc-07.log`）——POC-07 数值均引自本轮
- 验收 README：`docs/reports/acceptance/{WP-P1-004,005,007,008}/README.md`、`docs/reports/acceptance/WP-P2-001..013/README.md`
- M1 判定：`docs/reports/JPA-P1-收口与M1判定.md`
- 选型与门槛：`docs/adr/JPA-ADR-004-存储分层与选型.md`、`poc/reports/POC-07-实验报告.md`（§8 主表、§9.2 门槛、§9.4/§9.5 两轮门禁复跑对照）
- 台账：`docs/reports/JPA-P1-工作包台账.csv`（27 行）
- 夹具索引：`tests/fixtures/INDEX.csv`、`tests/fixtures/README.md`
- 追溯与风险：`docs/reports/JPA-P0-003-追溯矩阵.md`（§3.2 已回填 13 个 P2 工作包 + POC-07 的用例编号）、`docs/reports/JPA-P0-技术风险登记表.md`（R-11 降级保留、R-20 量化、新开 R-22~R-30）
- 文档定稿后复验：`docs/reports/evidence/POST-DOCS-VERIFY.txt`，当前含**四段**——**P2 首轮**（2026-11-29T22:51:29Z / 1 123 passed / 54 目标）、**P2 增补轮《文档定稿后复验（P2 增补轮：D-10 关闭后）》**（2026-11-30T01:28:17Z / 1 140 passed）、**《§24.2 溯源字段补全后的复验》**（2026-11-30T01:48Z 后 / 1 143 passed，**该轮已被 §9.1 的 mtime 取证判为证据过期、不可用于交付**）与 **《时限分支修复后的复验（P2 收尾）》**（2026-11-30T02:12Z / 交付态 **1 144 passed / 0 failed / 55 目标 / ignored 3**、poc **56 passed 实跑**）；P1 轮（2026-11-28T23:45:52Z / HEAD 37b6c806）的复验正文已被 P2 首轮覆写，仅在该块 §5 保留差异引用：`fmt` exit 0、`clippy -D warnings` exit 0 且 0 条 error，并附 +17、+3 与 +1 三次增量的用例名差集分解（见本文 D-15/D-16/D-17 与风险登记表 R-11/R-29/R-30）
- 上述复验的**原始输出已归档**（不再仅引用 `/tmp`）：`docs/reports/evidence/POST-DOCS-VERIFY-24_2-test.log`（全库测试，从副本重算得 1 143 passed / 55 个 `test result: ok`）与 `POST-DOCS-VERIFY-24_2-clippy.log`（clippy，0 条 error）；WP-P2-011 修复轮同样已归档（共 8 份）：`POST-DOCS-VERIFY-LIMITS-{fmt,clippy,clippy-full,test,rerun-test,rerun2-test,failing-test,poc-test}.log`（测试轮 2026-11-30T02:12:24Z 采集、复现轮 02:17:10Z，`--no-fail-fast` 以保证 55 个目标全部执行而非遇错即停；`failing-test` 是**修复前的红**，用作缺陷反证；`rerun-test` / `rerun2-test` 与 `test` 的用例名集合 `diff` 均为空（三轮计数一致，第三轮因 §9.6 的 mtime 异常而重跑）。本轮新增四份归档后的路径数以 §1 为准（它只会因继续追加证据而变大）。

### 9.1 计划 §11「测试与质量门禁」三项逐条取证

上面两条只写了「做了」；本节把计划 §11 的三句原文拆到可核对粒度，并区分「按名字模式统计」与「实际执行过的用例」（后者名字均取自代码，可在 `20261130T010659Z/04-test.log` 里逐条找到）。

**（1）`scripts/quality-gate.sh` 扩展**

| 计划原文 | 实现位置 | 本轮证据 |
| --- | --- | --- |
| 新增 `12-poc-07`（`cargo run --release -p poc-07-storage`） | `quality-gate.sh:328-329`（存在性 + `SKIP_POC` 双条件）+ `run_poc_07()`（必须显式带 `-- run` 子命令，否则只打 help） | 实跑日志 `20261129T153953Z/12-poc-07.log`；本轮以 `--no-poc` 跳过并在 `summary.txt` 留 `10/11/12-poc-run=SKIPPED(--no-poc)` 行 |
| 新增 `13-baseline`（产 CSV 而非断言） | `run_baseline()` 调 `scripts/baseline.sh`；默认不跑，需 `--baseline` | `summary.txt`：`13-baseline=SKIPPED(需 --baseline)`；基线数值在 `docs/reports/baseline/` |
| 归档目录生成 `index.md`（P1 遗留项 7） | `write_run_index()` + `write_catalog_index()` | `20261130T010659Z/index.md`（本轮步骤/结果/大小）与 `docs/reports/evidence/index.md`（存量轮列表） |
| PoC console 统一脱敏 `/Users/` | `REDACT_RULES` + `redact_file()` 在唯一写盘出口 `run_step()` 处生效（`quality-gate.sh:103-132`；PoC 代码管不到 `Compiling … /Users/…` 这类 cargo 自己的输出），PoC 产物文件侧另有 `poc-07` 的 `redact()`；`15-redact-scan` 自检 | `15-redact-scan=PASS`；`scan_archive()` 只报「哪个文件几条」而不打印命中行，避免命中的真实路径被再脱敏洗白 |

为何本轮不重跑 PoC（一轮定稿纪律的直接要求）：计划 §11 明写「文档定稿后…不重跑 PoC（重跑会刷新逐轮数值使文档失配）」，而 `10/11/12` 三步会覆写 `poc/reports/data/POC-0X-*.json`——那些正是 POC-07 报告 §8/§9 逐表引用的原始数据。`poc/` 侧自上一轮零改动（`poc/poc-07-storage/src/` 文件修改时间均为 11-29，早于 `20261129T153953Z`），因此给门禁加了 `--no-poc` 开关（`quality-gate.sh:53/322-335/342-344`），**只跳过三个实跑步骤与依赖它们的 `14-console-sync`**，而 `06~09` 照常执行并全绿——其中 `09-poc-01` 也是 `cargo test` 而非 `cargo run`，不覆写任何报告文件，因此不需要一并跳过。跳过是否成立的条件由 `summary.txt` 与代码注释逐轮可查，不是一个隐式豁免。

**（2）架构守护扩展（`crates/application/tests/architecture_guard.rs`，8 用例全绿）**

| 计划禁边 | 守它的用例 |
| --- | --- |
| `domain → rusqlite` | `domain_and_kernel_stay_free_of_infrastructure_and_ui` |
| `storage → app-*`、`query → app-*`、`data-access → app-*` | `p2_infrastructure_crates_stay_below_the_application_layer`（对 `jpa-storage`/`jpa-query`/`jpa-data-access`/`jpa-data-format` 四包逐一 `assert_no_edge`，并先断言四个包存在以免禁边在空转） |
| 全图无环（沿用 `cargo metadata`） | `the_internal_dependency_graph_is_acyclic`（Kahn 拓扑，含 build-dependencies） |
| 本轮额外加（非计划原文，但不加则约束可被默默绕过） | 层内方向三条：`storage ↛ {data-access,query,data-format}`、`data-format ↛ {data-access,query}`、`data-access ↛ query`；`domain_objects_own_a_real_persistence_channel`（「落库通道必须真实存在」）；`the_nine_planned_crates_are_all_present`、`application_service_stays_entry_point_agnostic`、`parser_and_analysis_crates_may_not_reach_the_entry_points`、`entry_crates_depend_on_the_application_layer_and_nothing_upward` |

**（3）损坏 / 截断输入的负例（Fuzz 不在本轮，P3 交付）**

| 覆盖面（计划原文：「覆盖导入器与列式读取」） | 实际执行用例 |
| --- | --- |
| 列式读取 | `payload_bit_flip_is_caught_by_block_crc`、`header_bit_flip_is_caught_even_for_skipped_blocks`、`truncated_tail_is_not_read_as_a_valid_file`（`storage/src/columnar/reader.rs`）；`corrupted_and_truncated_files_are_refused`（`storage/tests/columnar_roundtrip.rs` 8 项）；`verify_file_rejects_summaries_that_do_not_match_the_part`、`missing_part_files_are_listed_not_panicked` |
| 导入器（解析侧） | GC Log：`truncated_log_marks_partial_and_never_fabricates_duration`、`validate_flags_suspected_multi_line_or_truncated_input`；Thread Dump：`truncated_deadlock_section_is_flagged_partial`、`smr_length_cross_check_exposes_truncated_dump`；JFR：`truncated_final_chunk_is_reported_not_silently_accepted`、`incomplete_header_is_file_truncation`、`print_json_rejects_garbage_and_caps_arrays`；时间解析：`trailing_garbage_is_rejected_not_truncated` |
| 导入流水线（落库侧） | `an_unrecognisable_file_fails_without_leaving_a_running_parse_task`、`the_sink_refuses_empty_batches_and_writes_after_finish`、`parser_issues_land_in_data_quality_with_the_seven_fields` |
| 导出/归档写侧（本轮新增） | `a_tampered_part_fails_the_independent_recheck`、`a_write_failure_aborts_the_batch_and_lands_no_version`、`a_published_but_uncommitted_export_is_recoverable`、`a_vanished_part_after_publication_is_flagged`（`data-access/tests/columnar_export.rs` 9 项） |
| 断电点 | `completing_a_commit_does_not_upgrade_a_partial_dataset`、`published_but_uncommitted_batch_is_completed_after_restart`、`missing_published_file_demotes_the_dataset_and_needs_attention`、`crash_while_preparing_rolls_back_and_purges_temp_files`（`storage/tests/crash_recovery.rs` 9 项） |

负例的共性断言口径是「**不得退化成沉默成功**」：拒收、降级为 PARTIAL、或显式报错三者之一，但不允许给出与完好输入相同的结果。如实登记两个未覆盖项：(a) 没有随机字节 fuzz（已排期 P3）；(b) 列式负例只针对本工具自研 `JCOL` v1 的 CRC 布局，不含外部构造的对立实现或全零/超大头部长度字段的边界 fuzz。

### 9.2 口径冻结规则（本文之后不再回填的理由）

本轮文档返工的根因不是内容缺失，而是**同一个易变数字被抄进了多处正文**：每追加一份归档
日志，未提交路径数就 +1，于是 4~5 处引用集体过期。约定如下，此后不再逐处追平：

| 口径 | 唯一权威出处 | 其他文档的写法 |
|---|---|---|
| 未提交路径数 | 本文 §1 的 Git 行 | 「以 §1 为准，该数只增不减」，不复制绝对值 |
| 全库测试数 | 本文 §1 测试总量行 + 其点名的归档日志 | 必须同时给**轮次 + 日志文件名**，孤立数字视为无效 |
| 门禁步结论 | `docs/reports/evidence/<轮>/summary.txt` | 只引轮号 |
| 单个用例是否存在 | 对应 `*.log` 的 `^test ... ok$` 行 | 只引用例名 + 日志名 |

能让已发布数字**作废**的只有两件事：

1. 又发生一次代码改动 —— 必须重跑计划 §11 的四项复验，并在 `POST-DOCS-VERIFY.txt`
   **新开一节**登记（旧节保留为历史事实，不改写）；
2. 归档日志的 mtime 不晚于最晚代码改动（D-17 型失效）—— 该轮证据整体作废，重跑。

纯文档编辑**不使数字失效**，取证方式是一次 `find crates poc -name '*.rs' -newer <归档日志>`
返回空（`POST-DOCS-VERIFY.txt` §7 记录过一次）。按本规则，本文与 13 份 WP README 的测试数自 **1 144**
起冻结；后续若只写文档，不再改动任何计数。

## 10. M2 转判定与收尾记录（P3 Stage A）

本节**不改写 §7**（那一节的 `M2-CONDITIONAL` 是 2026-11-30 的历史事实，按 §9.2 的冻结规则保留），只记录它后来怎么变、凭什么变。

**1）DoD-4 的未过项已解除，M2 转达成（带限制）**

- §7 当时唯一的 ✗ 是 DoD-4（B `concurrent-read` 202.56 ms > 门槛 181.91 ms）。现按 §7 给出的**第一个**解除条件（复测通过）处置：`POC-07-实验报告.md` §9.6 的单臂隔离 24 样本 p95 **141.28 ms ≤ 181.91 ms**（余量 22.3%），p50 127.01 ms 与基线四轮中位 133.61 ms 同量级⇒ §9.5 担心的「分布整体右移」未被复现，原超门槛是**三样本抽到暖机窗口的采样位置效应**。
- **没有动门槛值**：§9.2 的 14 项门槛一字未改，第二个解除条件（新 ADR 修门槛）未启用——因为臂序反序控制两轮方向不一致，不满足计划 §1 要求的「两轮方向一致」前提。
- 因此按 `JPA-09-005` §6 的三判据：全部 P2 工作包 ACCEPTED ✓、DoD 全项满足 ✓、证据归档 ✓ ⇒ **M2 转达成**，但结论级别取 `JPA-09-005` §2.1 允许的 **PASS_WITH_LIMITATIONS**：限制是 POC-07 本身仍为 PASS_WITH_LIMITATIONS（R-22 的 Arrow/Parquet 两臂 `NOT_COMPARABLE`、§12 第 4/5 条能力未验）与 R-26（全部结论只来自 macOS arm64）。**不得把它读成「存储选型已完全验证」**。
- 不反复重测凑 PASS：§9.6 是在 §9.5 已经判红之后按预定协议做的**一次**隔离复测，不是多次重跑取最优；两轮三臂轮（正序/反序）与隔离轮全部归档可查。

**2）D-11 已关闭，并被反向证据坐实**

§9.2 门槛表已逐条写进 `poc/poc-07-storage/src/report.rs`（`THRESHOLDS` 常量），超门槛退出码 3，所以 `12-poc-07` 的 `ok` 同时编码**结果正确性**与**性能门槛**。“退出码 0 ≠ DoD-4 通过”的设计缺陷不再存在。**反向证据**：P3 的第一次门禁重跑（已中止轮 `ABORTED-20261130T230756Z`）真的因「5 项超门槛」而把 `12-poc-07` 记为 `FAIL(rc=3)`——判红路径确实会执行，不是写了永不生效的 `if`。（那 5 项是 `A-sqlite` 的四个延迟场景 + `concurrent-read`，起测时 `load(1m)=13.4`，p50 涨至基线的 4.9×，属**外部负载污染**而非代码回归；证据 `poc/reports/data/GATE-A-{time-range,method-filter,thread-filter}.txt` 逐份带 `load average` 行。处置见 P3 清单 §0 的 O8 与 `ABORTED` 轮处置。）

**3）本文 §1 的 1 144 对当前工作树已过期，由 Stage A 归档轮重新证明**

按 §9.2 的失效规则第 1 条：c6b7478 之后又发生了**代码改动**（`crates/task/tests/isolation.rs` 的竞态修法：`submit()` 后立即读 `stats` 改为有界等待 2 s 的轮询断言）。改动只涉及测试文件的断言时序，**用例名集合不变**（`test isolation: 3 passed`），因此 1 144 这个计数预期不变，但它的支撑轮次（`20261130T010659Z/04-test.log`）对当前工作树不再成立。**本文不回填新数字**：P3 Stage A 含 PoC 实跑的唯一归档轮才是当前代码的权威证据，轮号与计数唯一权威在 `JPA-P3-首轮交付物清单.md` §1。本轮另两次中止的归档轮（`ABORTED-20261130T230505Z` 因 `04-test` 竞态、`ABORTED-20261130T230756Z` 因 `redact_file` 原地截断致 `16-poc-03` 假失败）均**不作交付证据**且**不删除**，以免只有成功轮才可见。

**4）R-30 的流程性根治（而非仅靠一次提交）**

P2 交付代码已落 HEAD `c6b7478`（§1），但真正的修复是后续流程：每个里程碑「先跑唯一一轮门禁并归档 → 只写文档 → 复验 → 提交」（P3 计划 §0 的 O5），配合本轮已接的 `src_digest` / `latest_code_mtime` / `archive_started` 三行自检，使「证据对应哪一份代码」可机器核对。因此风险表里 **R-30 转关闭**、**R-29 新增一例**（`isolation.rs` 的饱和断言竞态属其第二类：时间敏感断言）。

