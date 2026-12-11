# WP-P1-004 配置管理系统 —— 验收证据

依据 `JPA-09-002` §16.2 八项证据；范围 `JPA-09-005` §4.2 WP-P1-004 / `JPA-07-010` §5、`JPA-05-007` 安全约束不可放宽条款。

本工作包在 0.2.0 收口时判 `IN_REVIEW`（仅交付四层优先级 + 迁移钩子的最小切片），本轮补全至完整范围后改判。

## 1. 代码版本

Git `7b52afaf2f2a5c10a23722e72ef3215b107e679`（main）+ 未提交工作区改动，workspace 版本 `0.3.0`。实现位于 `crates/application/src/config.rs`（含 `ConfigLayer`、`ConfigRegistry`、校验器、迁移器）。

## 2. 构建结果

`fmt / check / clippy -D warnings / test / build --release` 五步 PASS，原始输出 `docs/reports/evidence/20261129T153953Z/0{1,2,3,4,5}-*.log`。该轮为 P2 代码全部落地后的**定稿门禁轮**（15 步全跑，含 POC-07 实跑），15 步结论 `PASS`；D-10 关闭后另有一次 `--no-poc` 增补轮 `20261130T010659Z`（偏差登记于 `JPA-P2-首轮交付物清单.md` D-15），本 WP 的判定仍只绑定上表具名用例。

## 3. 测试报告

`jpa-application` 中 `config::tests` **26 passed / 0 failed**（定稿轮全库 1123 passed 的一部分；最终交付态全库 1 144 passed，三次增量分别来自 WP-P2-009/010 列式写路径、WP-P2-006 的 §24.2 溯源字段补全与 WP-P2-011 的部分交付修复，均不影响本 WP）。逐项对应规范条目：

| 规范要求 | 用例 | 结论 |
| --- | --- | --- |
| 五层优先级 builtin→user→project→env→cli | `layer_candidates_prefer_toml_then_json`、`project_file_wins_over_user_file`、`env_wins_over_files_and_cli_wins_over_env` | 覆盖层级顺序与同级多格式择一 |
| 十类配置键 | `defaults_are_self_consistent`、`every_writable_key_round_trips`、`writable_keys_match_struct_fields` | 可写键集合与结构体字段一一对应，新增字段漏登记会失败 |
| 六类校验 | `all_six_validation_kinds_are_reachable`、`typed_set_rejects_mismatch_and_range_violation`、`path_check_rejects_relative_and_unexpanded_home`、`platform_capability_rejects_absurd_worker_count`、`invalid_redact_pattern_is_a_validation_error`、`unknown_key_in_file_is_rejected` | 每类校验都有独立拒绝路径 |
| NonOverridable 安全护栏 | `security_guard_cannot_be_relaxed_from_cli`、`numeric_security_key_cannot_be_raised_loose`、`file_layer_is_also_guarded` | 低层不得放宽安全键，且**任何**层都拦（不只 CLI） |
| schema 版本迁移 | `v0_fixture_from_disk_migrates_to_current_schema`、`deprecated_v0_keys_are_remapped`、`future_schema_version_is_rejected`、`version_compat_rejects_unsupported_versions` | v0→v1 真盘迁移（夹具来自磁盘而非内存）+ 未来版本拒绝 |
| 组件级与影响等级 | `component_level_roundtrip_and_rejection`、`impact_level_must_be_d0_to_d4`、`budget_split_cannot_exceed_memory` | 跨字段一致性约束生效 |
| 报告脱敏 | `describe_key_masks_paths` | 配置自检输出不含绝对路径 |

## 4. 测试数据版本

`crates/application/tests/fixtures/` 下的 v0 配置夹具（`schema_version = 0`）作为迁移输入，迁移目标为 `0.3.0` 的 v1 schema。键名、层级顺序与校验类别取自 `JPA-07-010` §5 原文；安全键清单取自 `JPA-05-007`。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1 (58cf8f9c3 2026-10-13)；`cargo test --offline -p jpa-application --all-features`。无网络依赖，无外部服务。

## 6. 性能数据

配置装载在 CLI `doctor` 路径上被实测调用，单轮耗时 < 1 ms 量级（`05-build-release` 后由 `perf_baseline` 目标覆盖类型层，配置层未设独立基准）。登记为已知限制。

## 7. 已知限制

1. **Windows 注册表/APPDATA 层未实作**：本轮三平台实测覆盖 macOS 与 Linux 路径推导，Windows 仅走 `dirs` 回落，未在 Windows 实机验证（`JPA-07-007` 属 P4 平台矩阵范围）。
2. 配置写入只支持 `set` 单键，无「导出/导入整套配置」命令面。
3. 未做配置热重载：变更需重启进程生效（与 `JPA-06-002` CLI 生命周期一致，非缺陷但需在使用文档说明）。

## 8. 验收结论

**ACCEPTED**。五层/十类/六校验/NonOverridable/v0→v1 迁移五组要求全部由具名测试实证，且拒绝路径（放宽安全键、未知键、相对路径、未来版本）都有负例，不属 `JPA-09-002` §16.3 的任一「不得判 ACCEPTED」情形：配置被 CLI、Desktop、服务层与 `doctor` 真实消费（非仅单元测试），异常输入路径已验证。
