# WP-P1-006 任务系统 —— 验收证据

依据 `JPA-09-002` §16.2；范围 `JPA-09-005` §4.2 WP-P1-006（任务状态机、取消、进度）+ WP-P1-007 薄切片（资源配额/准入）。

## 1. 代码版本

Git `37b6c80` + 未提交工作区改动。实现位于 `crates/task/src/`，分为 `core / manager / scheduler / resource / worker / persistence` 六个模块（**单 crate 内部分模块**，与 `JPA-07-006` §20.1「9 个独立 crate」的结构差异已登记）。

计划 §4 原拟按 §20.1 的 15 个文件名（definition/context/state/lifecycle/progress/transition/recovery/queue/priority/fairness/dispatcher/budget/allocation/admission/pressure/async_worker/cpu_worker/blocking_worker）逐一建文件，实际执行为**类型聚合进六个模块**（如 `definition/context/state/progress/transition/recovery` 入 `core.rs`，`queue/dispatcher/fairness` 入 `scheduler.rs`，`budget/admission/pressure/allocation` 入 `resource.rs`，三类 worker 入 `worker.rs`，`checkpoint/execution` 入 `persistence.rs`）——类型名与语义保持一致，文件粒度收敛。此差异如实登记。

## 2. 构建结果

`fmt / check / clippy -D warnings / build --release` PASS（`docs/reports/evidence/20261128T233344Z/0{1,2,3,5}-*.log`）。

## 3. 测试报告

| 目标 | 结果 | 覆盖点 |
|---|---|---|
| `jpa-task` 单元测试 | **42 passed / 0 failed** | 13 态状态机与非法边、按句柄出队 + `cancelled_in_queue`、重试错误分类、Queue Deadline 扫描、恢复分类与放弃、准入拒绝落 `REJECTED` |
| `crates/task/tests/isolation.rs` | **3 passed** | `cpu_pool_saturation_keeps_tokio_timer_overshoot_under_100ms`、`queued_job_cancellation_frees_the_pool_without_blocking_the_caller`、`blocking_and_cpu_pools_do_not_share_slots` |
| `crates/application/tests/task_lifecycle.rs` | **4 passed** | 提交→后台执行→进度；取消恰好结束一次；SQLite 持久化后进程内重启恢复；已完成任务不被下一轮启动重新扫描（DoD2） |

关键用例 `terminal_record_rejects_late_progress_and_completion`（`crates/task/src/manager.rs:1117`）为本轮新增回归：见第 7 节。

## 4. 测试数据版本

- 状态机 13 态与受控转换表取自 `JPA-07-006` §6.2/§6.3（记录原态/新态/时间/原因/来源/错误六要素）
- 进度模型取 §6.4：`total` 未知时 `percentage` 必须为 `None`
- 取消语义与 CPU Worker Pool 移植自 `poc/poc-01-execution-model/src/{cancel,cpu_pool}.rs`，其 3 个单测保留为回归门禁（ADR-001 N4）
- 持久化表 `task / task_checkpoint / task_execution`（§18.2）+ 扩展表 `task_transition`（超出规范，已登记）；恢复按 §18.3 七步
- 超时三类 Queue/Execution/Overall 取 §13.1；重试取 §13.2/§13.3（最大次数 + 指数退避 + 抖动 + 错误分类门控，格式错误/权限拒绝不自动重试）

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-task --all-features`、`cargo test --offline -p jpa-task --test isolation`；`rusqlite` 为 `bundled` 特性，SQLite 无需系统安装。

## 6. 性能数据

- CPU 作业满载期间 Tokio 定时器 overshoot 断言阈值 **< 100 ms**，实测通过（`isolation.rs` 用例即为断言本体，非人工读数）——支撑 DoD3。
- Desktop 侧同期帧间隔断言见 WP-P1-010 第 6 节。
- 单测总耗时：`jpa-task` 42 项 finished in 0.03 s；`isolation` 3 项 finished in 0.76 s（`04-test.log`）。

## 7. 已知限制

1. **本轮修复的真实缺陷**：`complete()` 早期版本先 `set_progress` 再 `transition_to`，对已被并发取消的任务会在被拒转换的情况下留下进度副作用（凭空多出 `total_units=Some(1)`、`stage="COMPLETED"`），违反 §6.1 终态唯一与 §6.4 不得伪造百分比；这是 `task_lifecycle` 取消用例的偶发失败根因（FAIL 归档 `docs/reports/evidence/20261128T233125Z/04-test.log`）。已改为先过状态机校验再写进度，并给 `report_progress()` 增加终态守卫；原用例连续 40 轮压测 0 失败。
2. 资源侧仅落地 `ResourceRequest/ResourceBudget/Admission` + held 字节记账，真实 RSS 计量（GlobalAllocator）留下一轮，**R-15 保持开放**。
3. 重试的退避抖动未做长时间随机分布统计验证。
4. `task_transition` 为超出规范的扩展表，正式存储仍归 WP-P2-007。

## 8. 验收结论

**ACCEPTED**。验收标准「任务可提交、执行、取消、查询，进度实时更新，重启后可恢复」由 `task_lifecycle.rs` 4 个端到端用例（含真实 SQLite 写入与进程内重建恢复）实证，满足 §16.1 全部九条，不属于 §16.3「仅通过单元测试」「结果无法追溯」情形。
