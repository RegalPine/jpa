# JPA P1 收口与 M1 判定

**判定对象**：`JPA-09-005` §4.2 P1（工程基础与产品骨架，M1 / 0.2.0）
**判定时间**：2026-11-30
**判定依据**：`JPA-09-005` §6「里程碑达成判定」+ `JPA-09-002` §16.1/§16.2/§16.3
**门禁轮次**：`docs/reports/evidence/20261129T153953Z/`（15 步全 PASS，该轮全库 1123 passed / 0 failed）。M1 判定只绑定本轮与 P1 四个 WP 的用例；D-10 关闭后的交付态全库为 1 140 passed（增补轮 `20261130T010659Z`，偏差 D-15），**增量不影响也不推翻 M1 结论**；§24.2 溯源字段补全 +3（偏差 D-16）、WP-P2-011 部分交付修复 +1（偏差 D-17）⇒ 最终交付态 1 144 passed（复验 `docs/reports/evidence/POST-DOCS-VERIFY.txt` §8/§9），两次增量同样不影响也不推翻 M1。

---

## 1. 为什么本文单独存在

0.2.0 收口时（`JPA-P1-首轮交付物清单.md`）有四个工作包判 `IN_REVIEW`：WP-P1-004 / 005 / 007 / 008。按 `JPA-09-005` §6，M1 要求「该阶段全部 P0 优先级 WP 达到 ACCEPTED，且 DoD 全项满足」，因此**当时不判 M1**。

本轮（P2 / 0.3.0）先执行 Stage A 把这四个包补全到规范完整范围，再执行 Stage B 的 13 个 P2 工作包。本文只处理 **P1 收口与 M1 判定**；P2 与 M2 见 `JPA-P2-首轮交付物清单.md`。

## 2. 四处补全的落点

| WP | 0.2.0 交付的切片 | 本轮补全 | 验收 README |
|---|---|---|---|
| WP-P1-004 配置管理 | 四层优先级 + `schema_version` 迁移钩子 | 五层（builtin/user/project/env/cli）齐全且 TOML 层与 JSON 等价；十类键与结构体字段一一对应；六类校验各有独立拒绝路径；NonOverridable 在**所有**层拦截放宽；v0 夹具从磁盘迁到 v1 | `acceptance/WP-P1-004/README.md` |
| WP-P1-005 日志系统 | JSON 结构化 + 按天轮转 + 单层脱敏 | §13.2 十字段「恰好十个键」基数断言；task/dataset/correlation 三级相关性链贯通到落库记录；按大小轮转（封顶 + 历史顺移）与按天双策略；键黑名单 + token/路径形状规则双层脱敏；坏正则报错不静默 | `acceptance/WP-P1-005/README.md` |
| WP-P1-007 资源管理 | `ResourceRequest/Budget/Admission` + `held` 字节记账 | 真实 RSS（两条来源交叉一致）、真实 `statvfs` 磁盘水位、真实 fd 上限；实测与账面冲突时以实测为准；槽位饱和表现为具名拒绝而非无界排队；接通服务层 `dispatch` 与 `doctor` | `acceptance/WP-P1-007/README.md` |
| WP-P1-008 安全与审计 | 判定接口 + `AuditEvent` 模型 + 追加写 | 七层策略引擎 + 五环境等级 + 63 组冲突矩阵穷举；审批令牌一次性消费 + 双人不同审阅人 + 拒绝 Agent 自评；§6.1 全 28 字段 / 七结局 / 九相关性 ID；§15.3 哈希链改写-插入-删除-空洞-重复-并发六类破坏可定位；写失败 fail-closed 且不阻断急停 | `acceptance/WP-P1-008/README.md` |

四份 README 均按 `JPA-09-002` §16.2 的八项证据（代码版本 / 构建结果 / 测试报告 / 测试数据版本 / 测试环境 / 性能数据 / 已知限制 / 验收结论）逐节填写。

## 3. DoD 逐条判定（JPA-09-005 §4.2 出口条件）

| # | DoD 原文 | 判定 | 证据（同一门禁轮实测） |
|---|---|---|---|
| 1 | Desktop 与 CLI 独立运行，调用同一 Application Service（集成测试证明） | **满足** | `crates/app-cli/tests/parity.rs` 4 passed、`crates/app-desktop/tests/parity.rs` 2 passed（两侧对同一服务断言同一结果）；`offscreen.rs` 6 passed 证明 Desktop 无头可跑；架构守护 `application_service_stays_entry_point_agnostic` |
| 2 | 创建 → 后台执行 → 进度 → 取消 → 持久化 → 重启恢复全链路通过 | **满足** | `crates/application/tests/task_lifecycle.rs` 5 passed：`submitted_task_runs_in_background_and_reports_progress`、`cancellation_stops_a_running_task_and_finishes_exactly_once`、`running_task_is_persisted_and_recovers_after_the_service_is_rebuilt`、`completed_tasks_are_not_rescanned_on_the_next_startup`、`p1_task_database_is_imported_when_the_service_boots` |
| 3 | CPU 密集任务不阻塞 Tokio 核心 Worker 与 UI（按 POC-01 方案落地并复测） | **满足** | `crates/task/tests/isolation.rs` 3 passed（含 `cpu_pool_saturation_keeps_tokio_timer_overshoot_under_100ms`）；`crates/app-desktop/tests/isolation.rs` 2 passed（`ui_frames_stay_responsive_while_the_cpu_pool_is_saturated`、`event_driven_refresh_does_not_poll_the_service_from_the_render_path`） |
| 4 | 依赖方向符合 JPA-09-003 §5，无循环依赖 | **满足** | `crates/application/tests/architecture_guard.rs` 8 passed，含 `the_internal_dependency_graph_is_acyclic`、`domain_and_kernel_stay_free_of_infrastructure_and_ui`、`p2_infrastructure_crates_stay_below_the_application_layer`、`the_nine_planned_crates_are_all_present` |
| 5 | 全部 WP 达到 ACCEPTED（按 JPA-09-002 §16 验收） | **满足** | 台账 11 行 WP-P1-001~011 全部 `DONE / ACCEPTED`（本轮前为 7 ACCEPTED + 4 IN_REVIEW） |

## 4. §16.3 八种「不得判 ACCEPTED」的逐条排除

| §16.3 情形 | 是否命中 | 排除依据 |
|---|---|---|
| 仅完成代码实现 | 否 | 四个包均有具名测试且进入定稿门禁轮的全库执行 |
| 仅通过编译 | 否 | `04-test=PASS`，1123 passed / 0 failed |
| 仅通过单元测试 | 否 | WP-004/005/007 均被服务层/CLI/Desktop 真实消费（`real_resource_limits_are_wired_and_visible_in_doctor`、`persisted_task_record_shares_the_log_correlation`、CLI/Desktop parity 双侧）；WP-008 完整性与审批走真实文件与重载路径 |
| 以 Mock 替代真实格式 | 否 | WP-007 用真实 `getrusage`/`statvfs`/fd 读数；WP-008 在磁盘 JSONL 上原地篡改；配置迁移夹具来自磁盘 v0 文件而非内存构造 |
| 只验证正常路径 | 否 | 每包都含拒绝/异常路径（安全键放宽、坏正则、账面有余量但实测超限、六种链破坏、写失败 fail-closed） |
| 未验证大文件与异常数据 | 部分不适用 | P1 四包不涉及大文件；大文件与损坏输入的验证在 P2 完成（`columnar_roundtrip` 负例、100 万行 PoC）。已在 §6 说明判定边界 |
| 解析结果无法追溯原始数据 | 否 | P1 无解析职责；P2 的 `a_row_returned_by_a_query_walks_back_to_the_exact_bytes` 覆盖此项 |
| 关键语义与规范不一致 | 否 | 层级/字段/等级/原则数量均以「与原文同名同数」的基数断言锁定 |

## 5. M1 判定

**M1 达成（0.2.0 范围于 0.3.0 代码基上补齐后判定）**。

判定成立的三条支撑：

1. `JPA-09-005` §6 的里程碑判据（全部 P0 优先级 WP ACCEPTED + DoD 全项满足 + 证据归档）逐条对上，见 §3 与台账。
2. 证据来自**同一轮**门禁归档，不存在「不同版本结论拼装」。
3. §16.3 八项排除逐条给依据，其中「未验证大文件异常数据」一项在 P1 范围内不适用，其覆盖位置已注明。

**版本口径**：M1 的产物版本仍是 `0.2.0`（`JPA-P1-首轮交付物清单.md` 归档口径）；本轮代码已推进到 `[workspace.package] version = "0.3.0"`。因此本判定是「**在 0.3.0 基线上回补并确认 M1 出口条件**」，不是重新发布 0.2.0。这一偏差登记为 D-1（见 `JPA-P2-首轮交付物清单.md` §4）。

## 6. 判定边界与不做的主张

- 未做 Linux/Windows 实机复跑：M1 的四项补全证据全部来自 macOS/arm64（Darwin 25.6.0）。平台矩阵属 P4 `JPA-07-007`，登记为 R-26。
- 未做 CI 流水线上线：门禁以本地 `scripts/quality-gate.sh` 执行并归档原始输出，`JPA-09-005` §4.2 交付物中的「CI 质量门禁流水线」目前只有等价脚本，无远端 runner。
- 性能数据以断言型实测为主（100 ms 定时器 overshoot、128 MiB RSS 响应），未建立趋势曲线；三处基线见 `docs/reports/baseline/`，首次采集即为本轮口径。
- 本文不判 M2；M2 判定见 `JPA-P2-首轮交付物清单.md` §5。
