# WP-P1-008 安全与审计基础设施 —— 验收证据

依据 `JPA-09-002` §16.2；范围 `JPA-09-005` §4.2 WP-P1-008 / `JPA-05-007`（策略与审批）、`JPA-05-008`（审计事件、完整性）。

本工作包在 0.2.0 收口时判 `IN_REVIEW`（仅交付判定接口 + 事件模型 + 追加写），本轮补全七层策略引擎、审批生命周期、哈希链与 fail-closed 后改判。

## 1. 代码版本

Git `7b52afaf2f2a5c10a23722e72ef3215b107e679`（main）+ 未提交工作区改动，workspace 版本 `0.3.0`。实现位于 `crates/security/src/{lib,policy,approval}.rs`、`crates/audit/src/{event,integrity,sink}.rs`，接线在 `crates/application/src/{service,security}.rs`。两个 crate 均 `#![forbid(unsafe_code)]`。

## 2. 构建结果

`fmt / check / clippy -D warnings / test / build --release` 五步 PASS；`clippy --workspace --all-targets --all-features -- -D warnings` 零告警（`docs/reports/evidence/20261129T153953Z/`）。

## 3. 测试报告

相关 **85 passed / 0 failed**：`jpa-security` 30（`policy::tests` 13 + `approval::tests` 10 + 顶层 7）、`jpa-audit` 单元测试 40、`crates/audit/tests/integrity.rs` 15。

**策略引擎（JPA-05-007 §5）**

- `seven_layers_and_five_environment_levels_are_named_per_spec` —— 七层与五等级**按规范原文命名**，不是自造标签。
- `every_layer_pair_resolves_to_the_stricter_side` —— 63 组层间两两组合全部归约为「更严的一侧」，冲突矩阵是穷举而非抽样。
- `numeric_limits_merge_to_the_strictest`、`stricter_policy_triggers_degrade_pause_or_stop` —— 数值取最严；超限触发降级/暂停/停止三档。
- `unknown_environment_is_not_treated_as_development`、`unbudgeted_task_is_denied_by_default` —— 未知环境**不**降级当开发、无预算默认拒绝。
- `posture_is_derived_not_decorated`、`risk_escalates_in_production_and_without_budget`、`session_risk_never_goes_down_below_its_highest_member` —— 风险是推导量，会话风险不因后续低危操作回落。
- `decision_carries_the_five_policy_version_fields`、`expired_policy_stops_applying`、`specification_example_organization_allows_but_application_denies` —— 决策带 §5.5 五项策略溯源；§5.2 原文示例（组织允许 CPU Profile、应用禁止 → 最终禁止）被逐字复算。
- `organization_defaults_satisfy_all_eleven_principles` —— 默认策略满足 §1.5 十一条基本原则（逐条映射，不合并）。

**审批流（JPA-05-007 §6）**

- `grant_issues_single_use_token_and_records_nine_spec_fields`、`second_consume_is_rejected`、`wrong_token_and_other_jvm_and_expired_are_all_rejected` —— 一次性令牌，九字段齐备，三种非法消费各自拒绝。
- `two_person_approval_needs_two_distinct_reviewers`、`self_approval_and_agent_approval_are_refused`、`double_person_rule_covers_critical_production_and_r4` —— 双人复核要求**不同**审阅人，且拒绝 Agent 自评。
- `revoke_follows_spec_and_blocks_consumption`、`check_reports_missing_available_and_spent`、`file_store_roundtrip_survives_reload`、`status_labels_are_stable_and_scope_covers_is_conservative` —— 撤销语义、三态查询、落盘重载、作用域覆盖判定偏保守。

**审计与完整性（JPA-05-008 §6.1/§15.3）**

- `event_model_covers_all_28_spec_fields`、`outcome_labels_match_the_seven_spec_values`、`event_type_and_operation_kind_cover_the_spec_tables`、`correlation_identifiers_cover_the_nine_spec_ids` —— §6.1 全字段 / 七结局 / 事件类型表 / 九相关性 ID 逐一对齐基数。
- `every_persisted_record_carries_the_five_integrity_fields`、`event_hash_matches_the_spec_formula_recomputed_independently` —— 哈希公式在测试里**独立重算**，不用被测实现的函数自证。
- `integrity::tests::verify_detects_rewrite_insertion_and_deletion`、`sequence_gap_is_detected`、`duplicate_event_id_is_reported_not_double_counted`、`concurrent_appends_produce_one_contiguous_chain_in_file_order` —— 改写/插入/删除/空洞/重复/并发六种破坏形态都能定位断点。
- `write_failure_is_fail_closed_and_rolls_back_the_chain`、`unwritable_path_fails_with_exit_code_16`、`secured_log_blocks_new_critical_work_and_never_blocks_emergency_stop`、`memory_sink_reports_itself_as_non_durable` —— 写失败即阻断受保护操作（fail-closed），但急停永不被阻断；内存 sink 自报非持久。
- `denied_events_carry_exit_code_and_policy_provenance`、`non_overridable_relax_attempt_is_audited_as_partial` —— 拒绝与放宽尝试都留痕并带退出码/策略溯源。

## 4. 测试数据版本

测试夹具为构造的审计事件流（含真实 `Provenance` 与 `PolicyDecision` 指纹）与被篡改的 JSONL 链文件（磁盘上原地改写第 N 行、插入、删除、截尾）。规范基准：`JPA-05-008` §6.1 字段表、§15.3 链式完整性；`JPA-05-007` §5 七层（§5.1 层级 / §5.2 优先级 / §5.5 版本）、§6 审批九字段、§1.5 十一原则。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-security -p jpa-audit --all-features`。完整性用例使用 `tempfile::TempDir` 上的真实文件链，并发用例为多线程同时 append。

## 6. 性能数据

`integrity.rs` 全目标 1.49 s（含七类篡改与并发追加），说明链校验为线性可承受；未做十万级事件的校验耗时曲线（登记为限制）。

## 7. 已知限制

1. **整段尾部截断不可本地检出**：`whole_tail_truncation_is_not_detectable_locally_and_the_limit_is_registered` 明确断言这一能力边界——本地链只能定位断点，不能证明「没有少写」。要覆盖需外部锚点（时间戳服务/异地备份），本轮未实现，已在风险登记表中保留。
2. `stripped_metadata_is_reported_as_unprovable_not_as_tampering` —— 元数据被剥离时判为「不可证明」而非「被篡改」，这是有意区分，但报告措辞需避免误读为安全。
3. **策略文件无签名校验**：完整性靠哈希链而非来源认证，无密钥基础设施可用（无网环境）。
4. 审计不做远端汇聚与检索，仅本地 JSONL + 校验命令。

## 8. 验收结论

**ACCEPTED**。理由：(a) 七层/五等级/十一原则/63 组冲突矩阵为穷举式断言；(b) 令牌一次性、双人复核、自评拒绝等安全语义均有独立负例；(c) 哈希链的六类破坏 + fail-closed 写失败路径在真实文件上实测；(d) 判定结果被 CLI 退出码（`ExitCode::PermissionDenied`/16）与审计落库真实消费，不属 §16.3「仅通过单元测试」。能力边界（尾部截断、无签名）在 §7 显式登记，不以「已实现」表述。
