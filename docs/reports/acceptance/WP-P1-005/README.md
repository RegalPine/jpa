# WP-P1-005 日志系统 —— 验收证据

依据 `JPA-09-002` §16.2；范围 `JPA-09-005` §4.2 WP-P1-005 / `JPA-07-010` §13（结构化字段、轮转、级别策略、相关性、脱敏）。

本工作包在 0.2.0 收口时判 `IN_REVIEW`（仅交付 JSON 结构化 + 按天轮转 + 单层脱敏），本轮补全后改判。

## 1. 代码版本

Git `7b52afaf2f2a5c10a23722e72ef3215b107e679`（main）+ 未提交工作区改动，workspace 版本 `0.3.0`。实现位于 `crates/application/src/telemetry.rs`（`LogFields`、`LogStatus`、`Redactor`、大小/按天双轮转 appender、tracing Subscriber 装配）。

## 2. 构建结果

`fmt / check / clippy -D warnings / test / build --release` 五步 PASS，原始输出 `docs/reports/evidence/20261129T153953Z/`。日志脱敏另由门禁第 14/15 步（`14-console-sync`、`15-redact-scan`）在 PoC 控制台输出上二次校验，均 PASS。

## 3. 测试报告

`jpa-application` 中 `telemetry::tests` **24 passed / 0 failed**。逐项对应规范：

| 规范要求 | 用例 | 结论 |
| --- | --- | --- |
| §13.2 十字段 | `json_line_has_exactly_the_ten_spec_fields`、`emitted_line_reaches_file_with_canonical_fields`、`tracing_macro_events_get_canonical_fields` | 断言的是**恰好**十个键，多写少写都会失败；宏事件与手工构造两条路径同一口径 |
| 字段语义 | `iso8601_utc_renders_known_instants`、`status_field_covers_task_state_labels`、`error_code_is_injected_from_error_kind`、`every_error_kind_maps_to_a_distinct_error_code` | 时间为 UTC ISO-8601；status 与任务状态标签同源；每个 `ErrorKind` 有唯一 `error_code` |
| 相关性链 | `correlation_namespaces_are_isolated`、`correlation_text_carries_and_validates_the_namespace`、`persisted_task_record_shares_the_log_correlation` | task / dataset / correlation 三级贯通到落库记录，跨命名空间不误连 |
| 级别策略 | `component_levels_become_target_directives`、`unknown_component_stays_visible_in_plan` | 按组件设级，未知组件不被静默丢弃 |
| 大小轮转 | `size_rotation_caps_current_file_and_history`、`rotation_shifts_history_names_by_one`、`daily_appender_is_used_when_size_rotation_off` | 当前文件封顶、历史名顺移、关掉大小轮转才回落到按天 |
| 规则化脱敏 | `regex_rules_mask_matching_values`、`token_shaped_fields_are_masked`、`user_paths_are_masked`、`config_extra_keys_extend_the_blacklist`、`path_redaction_can_be_disabled_but_key_rules_stay`、`jvm_payload_and_trace_attributes_are_not_written_in_full` | 键黑名单 + 形状规则（token/路径）双层；关闭路径规则时键规则仍然生效 |
| 异常输入 | `invalid_regex_is_reported_not_silently_dropped`、`oversized_values_are_clipped_with_visible_length` | 坏正则报错而非静默忽略；超长值截断并保留可见长度标记 |
| 可自检 | `preview_exposes_rotation_and_unapplied_rules` | 预览命令同时暴露轮转配置与**未生效**规则 |

## 4. 测试数据版本

测试内嵌样本取自真实错误码枚举（`jpa-kernel::ErrorKind` 全量）与任务状态标签集；超长值夹具为 1 KiB+ 文本。字段清单基准为 `JPA-07-010` §13.2 原文十字段。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-application --all-features`。轮转用例在 `tempfile::TempDir` 中真实落盘后重新读取，不用内存缓冲断言。

## 6. 性能数据

未做日志吞吐基准。截断策略（`oversized_values_are_clipped_with_visible_length`）保证了单行上界，但每秒行数与写入放大未量化。登记为已知限制。

## 7. 已知限制

1. **无异步批量落盘**：当前为同步 appender + 内部锁（`secured_log_serialises_concurrent_writers_through_a_shared_sink` 证明并发安全），高并发采集场景的写放大留待 P3 与统一事件管线一起实测。
2. 未接入远端日志/OTLP 导出，仅本地文件。
3. 轮转保留份数可配但无跨工作区全局配额（磁盘水位由 WP-P1-007 的资源准入负责，两处不重复计量）。

## 8. 验收结论

**ACCEPTED**。十字段由「恰好十个键」的基数断言锁定，轮转与脱敏都有正例 + 负例，且日志字段被任务落库记录共享（`persisted_task_record_shares_the_log_correlation`）——不存在 §16.3 所列「仅通过单元测试」「只验证正常路径」情形。与 0.2.0 的 `IN_REVIEW` 差异在于级别策略、大小轮转、规则化脱敏三项本轮已实装并实测。
