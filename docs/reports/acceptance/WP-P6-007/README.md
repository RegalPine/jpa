# WP-P6-007 异步上下文关联 —— 验收证据

依据 `JPA-09-002` §16.2；包名取该规范 §11 `JPA-WP-P6-007`（实现 Executor、Future、CompletableFuture 和 ForkJoinPool 关联）。规范来源 `JPA-02-008` Trace/Span 本体、`JPA-04-009` Trace 关联分析、`JPA-01-008` 调用链分析。

## 1. 代码版本

Stage 5 commit `fba7cc1`（main）；`domain` 侧 `AsyncContextLink` 在 Stage 2 commit `69b89b6`。实现位于 `crates/analysis-trace/src/async_context.rs`（9 例）。**本包核心风险是「线程池复用造成跨请求错误归属」**，plan §Stage 5 明文要求负例：同一 worker 先后跑两个 traceId。

## 2. 构建结果

唯一 P6 门禁轮 `docs/reports/evidence/20261203T161148Z/`。本包直接目标：**`jpa_analysis_trace` lib 48 passed**（async_context 9 例在内）+ `tests/golden_trace.rs` 13 例（`c3_pool_reuse_yields_no_cross_request_misattribution`、`c4_async_chains_partition_without_losing_the_gaps`）+ `jpa_analysis_thread` `tests/guardrails.rs` 12 例内的归属防线 + CLI `jpa trace link` 黑盒。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| worker 无身份 | `a_worker_never_proves_request_identity` | 线程名/worker 编号**永远不能**证明请求身份（POC-12 误归属 0 的机制保证） |
| 白名单精确 | `the_async_marker_whitelist_is_exact` | 异步标记白名单精确匹配，不做前缀/模糊命中 |
| Carrier 择取 | `carrier_choice_prefers_the_executing_pool` | 多候选时按实际执行池择取，且择取理由随结果输出 |
| 分组来源 | `reuse_groups_are_derived_from_the_data_alone` | 复用分组只由数据推出，不引入外部假设 |
| 跨请求负例 | `a_two_trace_pool_case_yields_no_cross_request_leak` | 同一 worker 跑两个 traceId 的构造件：**不得**出现跨请求泄漏 |
| 反向检出 | `a_parent_attached_to_another_request_is_reported_as_a_leak` | 真发生错挂时必须报出泄漏（防空跑，与上一行成对） |
| 空输入不通过 | `an_empty_case_list_does_not_pass_the_gate` | 空用例列表不能让门自发通过（防「0 误归属」是假绿） |
| 队列等待 | `queue_wait_stays_absent_without_a_submission_event` | 没有提交事件就没有排队等待，绝不从时间差反算 |
| 身份唯一来源 | `a_thread_entity_index_is_the_only_source_of_thread_identity` | 线程身份只认 `domain` 线程索引，字符串名不作为身份 |
| golden 对账 | `golden_trace.rs::c3_pool_reuse_yields_no_cross_request_misattribution` + `c4_async_chains_partition_without_losing_the_gaps` | `GD-P25` 实测 `reuse_worker_count = 12`（口径：`reuse_groups` 定义——`jpa.thread` 非空且 distinct traceId 数 > 1 的 worker 数；180 Span / 19 worker 中 12 个满足，可只用 `tests/fixtures/.../raw/otlp-trace.json` 重算）、`misattributed = []`；异步链 114 / 可追根 108 / 断链 **6** 逐数命中 |

## 4. 测试数据版本

`tests/fixtures/trace/GD-P25-jdk21-otlp-json-spans/raw/otlp-trace.json`（POC-12 自产导出件，180 Span / base64 id）+ `tests/golden/trace/`（3 份）+ Stage 0.5 五件 OTLP 夹具（`INDEX.csv` 入账）。

## 5. 测试环境

Darwin 26.7.3 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`；OTLP 解码走 `jpa-parser-otel`（自研，零外部依赖，O3 / D-93）。

## 6. 性能数据

关联按 Span 数线性 + 线程索引哈希查找；未做 10⁵ Span 实测曲线（同 D-90 族）。`max_hops` 预算旋钮在 CLI 侧可传（`TraceAnalyzeArgs.max_hops`），超预算降级为 Partial 有断言。

## 7. 已知限制

1. **夹具是自产的**：`GD-P25` 由 POC-12 的 JVM 侧导出，非真实 OTel SDK 采集件——「跨请求 0 误归属」是**在该夹具上的观测**，不得外推为「关联策略在任意 OTLP 数据上可靠」（⇒ plan §风险表第 2 行 / 入口文档偏差）。
2. 没有 JFR 提交事件通道，排队等待时长在本轮恒为缺席。
3. ForkJoinPool 的 work-stealing 迁移路径只有构造用例，无真实数据夹具。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。本包的判据是「负例 + 反证成对」：既证明不错挂（`a_two_trace_pool_case_yields_no_cross_request_leak`），也证明错挂能被检出（`a_parent_attached_to_another_request_is_reported_as_a_leak`），并防住空跑假绿（`an_empty_case_list_does_not_pass_the_gate`）。满足 §16.3 第 4/5/6/7 条。
