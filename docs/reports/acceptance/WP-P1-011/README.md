# WP-P1-011 Application Service —— 验收证据

依据 `JPA-09-002` §16.2；范围 `JPA-09-005` §4.2 WP-P1-011（应用服务 + DTO/Domain 分离 + 事件订阅）+ `JPA-09-003` §4.2.1、§8.1。

## 1. 代码版本

Git `37b6c80` + 未提交工作区改动。实现位于 `crates/application/src/{service,config,telemetry,dto}.rs` 与 `crates/contracts/src/lib.rs`（`doctor` 报告类型与检查项实现在 `service.rs` 内，未单独建文件）。

## 2. 构建结果

`fmt / check / clippy -D warnings / build --release` PASS（`docs/reports/evidence/20261128T233344Z/0{1,2,3,5}-*.log`）。

## 3. 测试报告

| 目标 | 结果 | 覆盖点 |
|---|---|---|
| `jpa-application` 单元测试 | **20 passed** | `submit_and_complete_updates_counters_and_audit`、`cancel_in_queue_is_terminal_and_audited`、`doctor_reports_all_checks`、`version_and_snapshot_are_serializable`、`null_sink_can_be_subscribed`、`dto_projects_state_and_progress_without_forging_percentage`、`parity_counters_have_eleven_fields`、`doctor_report_exit_code_tracks_worst_check`、配置层级与 schema 迁移 6 项 |
| `jpa-contracts` 单元测试 | **3 passed** | `percentage_is_absent_when_total_unknown`、`event_keeps_event_time_and_collection_time_apart`、`null_sink_accepts_all_callbacks` |
| `tests/architecture_guard.rs` | **6 passed** | 9 crate 齐备；domain/kernel 不依赖基础设施与 UI；application 与入口无关；parser/analysis 不得反向触达入口；内部依赖图无环；入口只依赖应用层（DoD4） |
| `tests/task_lifecycle.rs` | **4 passed** | 服务层端到端生命周期与恢复（DoD2） |

对外能力：`version / doctor / submit_task / list_tasks / cancel_task / task_status / config / config_set / snapshot_dto / recover / run_demo_scenario`，另有 `subscribe(Arc<dyn ProgressSink>)`。

## 4. 测试数据版本

- `ProgressSink` trait 落在 `crates/contracts`（`contracts/src/lib.rs:83`，`Send + Sync + 'static`）——与计划 §6「在 application 内定义」的表述有**位置差异**：抽到 `contracts` 后两个入口可共用同一订阅契约而无需理解应用内部，依赖方向仍满足 §4.2.1。已登记为偏差。
- 架构守护用例基于 `cargo metadata` 的真实依赖边，非硬编码清单。
- DTO 与 Domain 分离按 `JPA-09-003` §8.1；`ErrorKind → ExitCode` 复用 WP-P1-003 映射。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-application -p jpa-contracts --all-features`、`cargo test --offline -p jpa-application --test architecture_guard --test task_lifecycle`。

## 6. 性能数据

`jpa-application` 20 项单测 finished in 0.02 s；`architecture_guard` 6 项 finished in 0.02 s；`task_lifecycle` 4 项 finished in 0.19 s（含真实 SQLite 与后台 pump 线程）。未做服务吞吐基准（无并发多任务压测需求，留下一轮）。

## 7. 已知限制

1. **本轮修复的真实缺陷（触发源在此）**：`service.rs` 的执行 pump 在 `run_cpu_demo` 返回错误时会兜底调用 `manager.complete(task_id)`。若取消在 `dispatch_next` 置 Running 之后、Worker 校验状态之前到达，该兜底会污染已落 `CANCELLED` 的终态记录。模型层加上终态守卫与顺序修正后，该兜底变为「被拒且无副作用」，pump 代码本身未改。详见 WP-P1-006 第 7 节。
2. `ProgressSink` 事件通道为进程内队列，溢出丢最旧并计数，跨进程/远程订阅未实现。
3. `doctor` 检查项为本轮最小集（配置、目录、存储、线程池、策略），未覆盖 JVM 可达性与数据源探测。
4. 服务未做并发多租户隔离，`principal` 仅用于审计标注。

## 8. 验收结论

**ACCEPTED**。验收标准「应用服务层为 CLI 与 Desktop 提供同一套业务能力」由两件事共同实证：① `architecture_guard` 6 项断言服务层不依赖 `clap`/`eframe` 且依赖图无环（DoD4）；② `app-cli/tests/parity.rs` 与 `app-desktop/tests/parity.rs` 对同一用例断言 11 项业务计数与 DTO 摘要完全一致（DoD1）。因此不属于 §16.3「仅通过单元测试」。
