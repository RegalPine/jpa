# WP-P2-011 统一查询接口 —— 验收证据

依据 `JPA-09-002` §16.2；实现清单 §7 `JPA-WP-P2-011`：时间查询、JVM 查询、线程查询、方法查询、事件查询、Trace 查询、来源查询（七类接口）。规范来源 `JPA-07-005` §12（数据读取与查询：12.1 统一读取接口 / 12.2 查询类型 / 12.3 谓词下推 / 12.4 分页 / 12.5 查询限制）；`JPA-02-012` §12。

## 1. 代码版本

Git `7b52afaf2f2a5c10a23722e72ef3215b107e679`（main）+ 未提交工作区改动，workspace `0.3.0`。实现位于 `crates/query/src/{request.rs,service.rs,reader.rs,limits.rs,correlation.rs}`；集成证据 `crates/query/tests/{limits.rs,cross_source.rs}` + `crates/application/tests/import_e2e.rs`。

## 2. 构建结果

`jpa-query` 单元测试 **32 passed** + `tests/limits.rs` **17 passed** + `tests/cross_source.rs` **16 passed** = 65；`clippy -p jpa-query --all-targets --all-features -- -D warnings` 零告警。全库最终交付态 **1 144 passed / 0 failed / 55 目标**（另有 3 项按设计 `#[ignore]`，见交付物清单 §1），原始输出 `docs/reports/evidence/POST-DOCS-VERIFY-LIMITS-test.log`。

## 3. 测试报告（七类接口逐条）

| 清单项 | 入口 | 关键用例 |
| --- | --- | --- |
| 时间查询 | `Predicate::Time{start,end}` + `QueryKind::TimeRange`（`QueryRequest::time_range`） | `time_window_expands_to_both_bounds`（**闭区间两端都要展开**，漏一端就少一批边界事件）、`time_window_must_be_self_consistent`（start > end 在编译期拒）、`time_span_distinguishes_unknown_from_outside`（「不知道范围」与「范围外」是两种答案） |
| JVM 查询 | `Predicate::Jvm`；`TargetSchema::of(Jvm).jvm = Some("id")`（查 JVM 本体时身份列即主键），其他类查询上为 `jvm_instance_id` | `six_pushdown_dimensions_are_named_per_spec`（§12.3 六维**逐个命名**）、`every_promoted_column_exists_in_the_declared_schema`（`entity_store.rs:711`，**可下推的列必须在建表目录里真的存在**；`TargetSchema::of` 的注释明写「列名逐张表核对自 `migration.rs`」） |
| 线程查询 | `Predicate::Thread`；`TargetSchema` 在 `TimeRange/Stack` 下推 `thread_id`、在 `Thread` 查询下推 `id` | `wp_p2_002_thread_class_method_roundtrip_through_sqlite`（`thread` 表的 `java_thread_id / os_thread_id / thread_name / thread_type / java_state / daemon / priority` 提升列真实存在且可读回）；**载体线程未下推**，见 §7 第 2 条 |
| 方法查询 | `Predicate::Method`；`TimeRange` 下推 `method_id`、`Method` 查询下推 `id`，其余表为 `None` | `to_filter` 在 `column_for` 返回 `None` 时**整体返回 `None` 交由调用方报错**（不静默丢弃条件）；行级往返由 `wp_p2_002_thread_class_method_roundtrip_through_sqlite` 覆盖，端到端按方法过滤本轮**没有**用例，见 §7 第 3 条 |
| 事件查询 | `Predicate::EventType` → `event_type` 列文本匹配 | `six_spec_dimensions_are_named_and_only_five_are_numeric`、`compile_always_isolates_by_workspace_and_orders_by_rowid`（**任何查询都强制 workspace 隔离 + rowid 定序**，**跨工作区串数据与翻页漂移一起堵住**） |
| Trace 查询 | `Predicate::Trace` + `QueryKind::{Trace,Stack,Reference}` | `reference_query_carries_its_structural_condition`（引用类查询带结构条件，不是退化成文本匹配）、`eleven_query_kinds_are_all_distinct_and_mapped`（§12.2 十一类**互不相同且各有映射**） |
| 来源查询 | `with_filter(ColumnFilter{column:"source_id", op:In(...)})` + `cross_source_window` + `locate_event` | `each_dataset_gets_only_its_own_events_in_the_shared_window`（**同窗口三数据集各行其是**，不因 `event_record` 无 `dataset_id` 列而三份相同）、`a_dataset_without_registered_sources_is_refused_not_read_as_the_whole_workspace`（没登记来源就报错，**不退化成全工作区扫描**）、`a_non_queryable_dataset_is_named_by_state` |

**分页与游标**（§12.4）：`cursor_pages_refuse_custom_order`（游标翻页禁止自定义排序，否则 KEYSET 会漏/重）、`keyset_and_streaming_never_reread_or_drop_rows`、`offset_pages_jump_and_report_truncation`（WP-P2-010）。
**投影与拒绝**：`unsupported_predicate_is_rejected_not_ignored`（§12.3 之外：**不支持的谓词必须报错，不得静默忽略后返回超集**）、`unknown_dataset_is_named_not_silently_empty`（未知数据集点名报错而非返回空结果——空结果会被上层误读为「确实没有数据」）、`uncommitted_dataset_reports_no_input_instead_of_empty_result`。

收尾修复（本轮新增，属于真缺陷而非用例调参）：旧实现里 `drain()` 的 `admit_records` 失败分支会**丢弃刚刚取回的那一页**——而 `admit_records` 是先查时间/取消再算配额，所以「页已在预算内取回、记账时才发现超时」会走这条分支，使已完成的往返白做、那几行再也不会被任何一页交付（游标不推进）。复验时先以 `elapsed_budget_stops_a_long_drain_instead_of_running_it_out` 在全库并行负载下失败暴露（`已完成 2 次往返却交付 1 行`），单独重跑 7/7 绿只能说明它依赖时序，**不能说明实现正确**；因此做了两件事：

| 变更 | 内容 |
| --- | --- |
| 实现修正 | `crates/query/src/service.rs` `drain()` 的 Err 分支按命中类型分流：只有 `Records` 命中才留空（那几行属于下一次配额），时间/取消/内存命中时仍交付钳在剩余额度内的行并同步记账（新增 `Budget::account_records`，`crates/query/src/limits.rs`）；游标仍遵守「不得推进过未交付的行」。**另修一处同族漏读**：`has_more` 改为保守起步 `true`，否则首轮即撞截止时返回的是从未被存储回答过的 `false`，调用方会把截断当成「查完了」 |
| 用例加固 | `elapsed_budget_stops_a_long_drain_instead_of_running_it_out` 的断言从「一定非空」（依赖墙钟抖动）换成结构不变式 `rows.len() == round_trips`（页宽 1）+ `has_more` 必须为真；新增 `a_deadline_hit_after_a_completed_fetch_still_delivers_that_page`（30ms 预算：首轮开头必过截止检查、单行往返微秒级 ⇒ 稳定落进目标分支；同时断言 `usage.records == rows.len()`） |

**查询限制六维 + 取消（§12.5，DoD 的「不卡死」条款）**：`six_spec_dimensions_are_named_and_only_five_are_numeric`（六维命名齐全，其中一维非数值故不做数值比较）、`an_impossible_budget_is_rejected_at_validation_not_after_a_hang`（不可能的预算**在验证期拒**）、`concurrency_exhaustion_is_rejected_immediately_not_queued`、`concurrent_drains_on_a_shared_budget_never_exceed_it`（共享预算并发下**从不超发**）、`admission_permit_is_held_until_the_fetch_finishes`（令牌持有到取数结束，不是进函数就还）、`a_cancelled_token_stops_the_query_before_any_storage_round_trip`（**取消发生在任何存储往返之前**）、`cancel_beats_an_elapsed_deadline_in_the_reported_reason`（同时发生时原因报取消而非超时）、`record_budget_returns_partial_rows_and_never_skips`（行数预算截断但不跳行）、`an_exhausted_record_budget_reports_limited_even_when_data_remains`、`a_small_query_completes_without_being_truncated`、`elapsed_budget_stops_a_long_drain_instead_of_running_it_out`、`a_deadline_hit_after_a_completed_fetch_still_delivers_that_page`（**已取回的页不得因记账超时而被丢**）、`every_limit_kind_that_fires_is_named_in_the_outcome`（触发哪种限制必须点名）、`scanned_bytes_is_enforced_on_the_columnar_path_and_declared_unenforced_otherwise`（**扫描字节只在列式路径真强制，其他路径如实写进 `unenforced`，不假称已生效**）、`the_memory_probe_reports_its_own_source_or_says_it_cannot_measure`、`memory_check_is_three_state_and_never_claims_an_unmeasured_pass`（内存判定三态，**测不到就说测不到**）、`a_query_outcome_states_a_memory_verdict_of_some_kind`。

## 4. 测试数据版本

`limits.rs` 用 300 ~ 2 000 行种子数据集（`seeded(count)`）；`cross_source.rs` 用三个真实来源（GC 日志 / 线程转储 / JFR JSON）合成同窗口数据；所有分页断言以 `HashSet` 全等（不重读、不丢行）而非计数相等。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-query --all-features`。并发用例用真实线程 + 共享 `Semaphore` 预算，等待有超时上限（用「不卡死且可取消」的断言形态，不靠 `sleep` 猜时序）。

## 6. 性能数据

POC-07 §8.1 的查询延迟列即本层三个后端的 p50 对照（A 均值 23.2 ms / B 89.9 ms / C 3.3 ms）；最终轮逐场景数值见 `poc/reports/POC-07-实验报告.md` §9.5。**本层未单独做查询吞吐基准**，谓词下推的收益以「与暴力全扫逐行相等 + 跳块计数」的正确性等价形式验证（WP-P2-009 的 `pushdown_is_observable_through_the_backend_and_matches_brute_force`）。

## 7. 已知限制

1. **来源查询没有独立的 `QueryKind`/`PredicateKind`**：`JPA-02-012` §12.3 只定义六类谓词，加第 7 类会破坏基数守护；因此「来源查询」以 `extra_filters` + `cross_source_window` 的形态满足功能，**语义上是过滤条件而不是一等查询类型**。登记为偏差 D-7（规范内部冲突，不改规范）。
2. **载体线程（`carrier_thread`）未提升为列**：`Thread::promoted()` 只包含 `jvm_instance_id / java_thread_id / os_thread_id / thread_name / thread_type / java_state / daemon / priority`，载体关系随 `metadata_json` 落库。因此**按载体线程过滤不走谓词下推**（虚拟线程密集场景的载体维度查询会退化为全扫后过滤），已登记为待补项；同样 `java_state` 未观测时落 NULL（不猜 RUNNABLE），按状态过滤包含 NULL 行。
3. **方法维度缺端到端用例**：本轮三个真实夹具（JFR / GC 日志 / 线程转储）都不产生 `method_id` 过滤路径——`fixtures_real` 验证的是解析器路由与索引子句满足度，`import_e2e` 验证的是入库与回溯。因此「按方法查真实数据」目前只在列映射 + 合成行往返层面成立，需在 P3 接入真实 JFR 执行采样（`execution-sample` 带 method）后补一条用例。
4. `ScannedBytes` 限制在 SQLite 行式路径**未强制**（只在列式扫描路径强制），该事实由代码显式记入结果的 `unenforced` 列表，报告层不得宣称六维全生效。
5. 聚合类查询（分组统计、分位数）不在本层，属 P4/P5 分析层；本层只做「取行 + 下推 + 限量 + 可取消」。
6. 跨数据集关联查询的时间基准要求见 WP-P2-013（无时钟映射时**不产出关联**，不是产出低置信度关联）。

## 8. 验收结论

**ACCEPTED**。七类接口逐条有具名用例且覆盖到「拒绝退化」这一类最难自证的断言（未知数据集点名、无来源即拒、不支持谓词不静默忽略、取消发生在往返之前）；§12.5 六维限制中，无法强制的一维如实标注 `unenforced`、测不到的一维返回三态而非「通过」。偏差 D-7 是对规范内部冲突的登记，不是功能缺失的遮掩——来源可查、可回溯、可分批，且被 `import_e2e` 端到端消费。另需记下一件不利于自己的事实：§12.5 的部分交付语义在首轮验收时是**错的**（`drain()` 会丢弃已取回的整页），它只在全库并行负载下以偶发失败的方式暴露。按 R-29 的处置惯例（「门禁失败先单独重跑」）它很容易被当成一次假红结案——单独重跑确实 7/7 全绿，但那只证明它依赖时序、不证明实现正确；本轮把它修成结构不变式并补了确定性用例。
