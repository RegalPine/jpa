# WP-P2-013 数据关联基础设施 —— 验收证据

依据 `JPA-09-002` §16.2；实现清单 §7 `JPA-WP-P2-013`：身份关联、时间关联、线程关联、来源关联四类 + **保留依据与置信度**。规范来源 `JPA-02-011` §15.2/§15.3（关联类型、方法、十一项元数据）、`JPA-02-010`（证据与置信度）、`JPA-04-009`（Trace 关联分析的前置契约）。

## 1. 代码版本

Git `7b52afaf2f2a5c10a23722e72ef3215b107e679`（main）+ 未提交工作区改动，workspace `0.3.0`。实现位于 `crates/query/src/correlation.rs`（因果闸门 + `correlation` 表落库）与 `crates/query/src/service.rs::cross_source_window`；模型 `crates/domain/src/relation.rs`；集成证据 `crates/query/tests/cross_source.rs`。

## 2. 构建结果

`correlation::tests` **12 passed**、`tests/cross_source.rs` **16 passed**；与 WP-P2-011 合计 `jpa-query` 64 passed；`clippy -p jpa-query --all-targets --all-features -- -D warnings` 零告警。

## 3. 测试报告

**（a）四类关联逐条**（`recorded_correlations_round_trip_and_group_into_the_four_classes` 断言四类**各自成组且落库读回全等**；基数由 `four_classes_and_six_types_and_eleven_fields_have_spec_cardinality` 守住：四类关联 / 六种 `CorrelationType` / 十一项元数据）

| 清单项 | 建立依据 | 关键用例 |
| --- | --- | --- |
| 身份关联 | `EntityRef{EntityType, id}` 精确同一（同一 `jvm_instance_id` / `thread_id` / `method_id` / 同一实体主键） | `identity_evidence_outranks_temporal_coincidence`（**身份证据的置信上限高于时间巧合**，且是硬序不是权重调参）、`every_row_traces_back_to_the_record_it_came_from` |
| 时间关联 | 时间窗重叠 / 先后 / 包含三种形态，且必须先过时钟可用性闸门 | `overlap_alone_yields_coincidence_and_never_causation`、`containment_and_true_overlap_are_different_shapes_with_the_same_span`（包含与交叠是**不同关联形态**，不得都记成 overlap）、`sequential_windows_produce_precedence_not_overlap`（不相交只产生先后，不产生重叠）、**`indeterminate_time_blocks_temporal_correlation`**（时钟不确定 ⇒ 时间关联**被拦住**而不是照建）、`a_cross_clock_overlap_without_a_mapping_produces_no_correlation_at_all`（跨时钟域无映射 ⇒ **产出零条关联**，而不是低置信度关联） |
| 线程关联 | 同一 `thread_id` 上的事件序列 + 载体/虚拟线程映射（`JPA-02-011` §15.2 的因果维度） | `preconditions_report_names_the_violation`（前置条件不满足时点名是哪一条）、`row_roundtrip_preserves_the_decision`（判定结论随行落库不被重写） |
| 来源关联 | 行 → `source_id` + 字节区间 / 事件序号，回溯到原始文件 | `the_byte_range_locator_points_back_through_the_event_index_too`、**`derived_rows_are_counted_as_untraceable_instead_of_claiming_success`**（派生行算作「不可追溯」并计数，**不得宣称回溯成功**）、`a_dataset_without_registered_sources_is_refused_not_read_as_the_whole_workspace` |

**（b）因果闸门（本包最难、也最容易被做丢的一条）**

- `asserting_causation_always_fails_consistency` —— 只要记录里出现「因果」断言而缺少 §15.2 要求的支撑依据，一致性检查**必然失败**；
- `overlap_alone_yields_coincidence_and_can_never_be_recorded_as_causation`（集成层同名用例）—— 光有时间重叠**永远不能**被记成因果，只能记 `TemporalOverlap` 巧合；
- `gate_refuses_without_any_evidence` —— 无任何证据时闸门直接拒，不落「空关联」占位；
- `a_temporal_correlation_with_an_unsound_time_basis_cannot_be_persisted` —— 时间基准不牢靠的关联**写不进去**（持久层与闸门双重拦截，不是只在内存里判一次）。

**（c）保留依据与置信度（清单的第二半）**

- `strictly_below_keeps_the_value_inside_the_lower_band` —— 「严格低于」的置信度必须落在下带内，边界不越界（置信度不是随手填的浮点）；
- `the_confidence_ceiling_is_monotonic_in_evidence_strength` —— **置信上限随证据强度单调递增**（身份 > 时空同时吻合 > 纯时间重叠 > 巧合），单调性是断言出来的而不是文档里写着；
- `metadata_audit_distinguishes_not_applicable_from_missing` —— 十一项关联元数据里「不适用」与「缺失」**必须可区分**（否则报告无法判断是没查还是查不到）；
- `correlation_type_matches_jpa_02_011_s15_2`（基数守护）、`the_summary_line_agrees_with_the_traceability_counters`（**汇总行与可追溯计数器逐项自洽**，杜绝「汇总说 100 条、明细只有 98 条」）。

**（d）窗口与错误处理**

`an_inverted_window_is_rejected_before_any_dataset_is_touched`（倒置窗口在碰任何数据集之前拒）、`a_window_outside_a_dataset_span_names_the_dataset_instead_of_returning_empty`（窗口落在数据集跨度外要**点名是哪个数据集**）、`a_non_queryable_dataset_is_named_by_state`（不可查询数据集按状态点名）、`each_dataset_gets_only_its_own_events_in_the_shared_window`、`a_narrower_window_returns_fewer_rows_per_source_and_stays_traceable`、`a_cancelled_token_stops_the_cross_source_query_and_is_reported_as_cancelled`。

## 4. 测试数据版本

`tests/fixtures/INDEX.csv`（仓库根 `tests/fixtures/`）列出的三个已验收夹具与 `cross_source.rs` 内 `SPECS: [Spec; 3]` 的三源形状**同名同型**（`recording.jfr`/CPU_SAMPLE 4 事件、`gc.log`/GC_PAUSE 3、`thread-dump.txt`/THREAD_STATE 2，各自 `first_ms`/`step_ms` 错开以产生不重叠、包含、真交叠三种窗口形状）；但**本测试用的是测试内合成的字节镜像与行**，不读盘上夹具。盘上夹具的一致性由另一侧守住：`fixture_files_match_their_declared_size_and_digest`（字节数 + sha256 与 INDEX 声明不符即红）、`index_csv_declares_the_three_p2_fixtures_as_verified_and_collected`、`gd00{1,2,3}_*` 逐源满足索引子句。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-query --all-features`。`build()` 走 `Storage::in_memory`（**真实 rusqlite 内存库与真表，非桩实现**），关联记录经 `correlation` 表写入读回；文件态持久与重开句柄语义在 WP-P2-007/010 的 `TempDir` 用例里覆盖，本包不重复。

## 6. 性能数据

未做基准。跨源查询按数据集分次下推 `source_id IN (...)`，因此成本 = 数据集数 × 单集窗口查询；**未测**大数据集数量（>20 个来源）下的跨源放大，已并入 WP-P2-011 §6 的口径说明。

## 7. 已知限制

1. **对象/引用关联（堆内引用链）不在本轮**：四类清单里的「身份」按实体同一性实现，`JPA-02-004` 的对象引用图关联属 P4 的 `JPA-04-004/005`，本轮不提供 `ObjectReference` 关联类型（**未为凑四类而伪造语义**）。
2. 置信度是**上限 + 判定档位**，不是概率模型：不给「73.4% 是因果」这类数字，只给受证据强度约束的档位与保留依据，符合 §21.5 精神但需要上层报告适配呈现方式。
3. 跨时钟域关联在缺时钟映射时产出零条关联（安全侧偏置），代价是**真实的跨 JVM 关联会被静默漏掉**，只能从「不适用/缺失」审计区分中看出被拦比例。
4. `correlation` 表只有写入与按主体读取，**未做关联网络的传递闭包查询**（A↔B、B↔C ⇒ A↔C），属 P6 的根因分析引擎范围。
5. **本包的跨源用例不读盘上夹具**（见 §4），因此「真实 JFR 文件的跨源关联」未被直接验证；它与 WP-P2-011 §7 第 3 条属同一类缺口，均在 P3 接真实 Golden 数据后补。

## 8. 验收结论

**ACCEPTED**。四类关联各有建立依据与具名用例；清单第二半（保留依据 + 置信度）由**单调性与边界**两类断言守住，而非仅「字段存在」；最关键的一致性是：时间重叠不得升格为因果、时钟不可靠时不产出时间关联、派生行如实计入不可追溯、汇总与明细计数器自洽。这四条都是「宁可少结论也不给错结论」的方向，满足 §16.3 对「关键语义与规范不一致」的排除要求。
