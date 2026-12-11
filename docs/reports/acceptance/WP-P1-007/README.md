# WP-P1-007 资源管理系统 —— 验收证据

依据 `JPA-09-002` §16.2；范围 `JPA-09-005` §4.2 WP-P1-007 / `JPA-07-008`（内存/磁盘/句柄/并发预算、准入与背压）。

本工作包在 0.2.0 收口时判 `IN_REVIEW`，理由是唯一开放风险 **R-15**（RSS 只有账面推算、无实测口径）。本轮补全后 **R-15 关闭**，改判 ACCEPTED。

## 1. 代码版本

Git `7b52afaf2f2a5c10a23722e72ef3215b107e679`（main）+ 未提交工作区改动，workspace 版本 `0.3.0`。实现位于 `crates/task/src/{resource,budget,admission}.rs` 与 `crates/application/src/service.rs`（准入环境装配、`doctor` 展示、并发槽位派发）。

## 2. 构建结果

`fmt / check / clippy -D warnings / test / build --release` 五步 PASS，原始输出 `docs/reports/evidence/20261129T153953Z/`。

## 3. 测试报告

与本包直接相关的 **17 passed / 0 failed**，分四个测试目标：

| 目标 | 数量 | 关键用例 |
| --- | --- | --- |
| `crates/task/tests/resource_budget.rs` | 7 | 见下 |
| `crates/task/tests/isolation.rs` | 3 | `blocking_and_cpu_pools_do_not_share_slots`、`cpu_pool_saturation_keeps_tokio_timer_overshoot_under_100ms`、`queued_job_cancellation_frees_the_pool_without_blocking_the_caller` |
| `jpa-kernel` 记录预算 | 5 | `an_impossible_budget_is_rejected_at_validation_not_after_a_hang`、`an_exhausted_record_budget_reports_limited_even_when_data_remains`、`record_budget_returns_partial_rows_and_never_skips`、`elapsed_budget_stops_a_long_drain_instead_of_running_it_out`、`concurrent_drains_on_a_shared_budget_never_exceed_it` |
| `jpa-application` 接线 | 2 | `real_resource_limits_are_wired_and_visible_in_doctor`、`dispatch_stops_when_the_slot_budget_is_exhausted` |

`resource_budget.rs` 七项逐条对应 R-15 的关闭条件：

1. `a_real_128mb_buffer_moves_the_measured_rss_and_both_sources_agree` —— 真实分配 128 MiB（逐页写脏）后，**实测 RSS 发生变化**，且两条相互独立的来源一致：一是 `getrusage(RUSAGE_SELF).ru_maxrss` 的增量（走 syscall 读内核记账），二是 `CountingGlobalAllocator` 的 `live_bytes` 增量（自有计数器）。判定走 `CrossCheck::evaluate(rss_growth, live_growth, is_active, 0)` 必须得到 `Consistent`；断言前置条件包括 `CountingGlobalAllocator::is_active()`（否则「第二个来源就是假的」）与页大小枚举校验。账面 `held` 字节不再充当唯一依据。
2. `measured_memory_denies_even_though_the_ledger_still_looks_free` —— 账面有余量但实测逼近上限时**必须拒绝**，即实测优先于记账。
3. `the_disk_watermark_denies_before_the_write_happens` —— `statvfs` 真实读数参与准入，写在拒绝之后不会发生。
4. `a_probe_without_a_path_does_not_invent_a_disk_reading` —— 没有挂载点就**不虚构**磁盘读数（宁可少报，不得造数）。
5. `the_process_actually_reports_a_handle_limit_we_can_use` —— 句柄上限取自身进程真实值。
6. `handle_exhaustion_denies_while_the_arithmetic_path_accepts` —— 句柄耗尽这一维独立生效，算术预算放行也拦。
7. `saturated_slots_are_denied_instead_of_queued_forever` —— 背压表现为**具名拒绝**，不是无界排队。

## 4. 测试数据版本

夹具为动态分配的真实缓冲区（128 MiB）与临时目录（`tempfile::TempDir`）内的真实文件系统调用；无静态快照、无 mock 数值。上限值随运行机器变化，断言写的是**关系**（实测 vs 账面、拒绝 vs 放行）而非绝对数。

## 5. 测试环境

Darwin 25.6.0 arm64，8 逻辑 CPU / 16 GiB；rustc 1.99.1；`cargo test --offline -p jpa-task --test resource_budget`。Linux 侧走 `/proc` 读取路径，本轮未在 Linux 实机跑通（见 §7）。

## 6. 性能数据

- CPU 池饱和时 tokio 定时器 overshoot **< 100 ms**（`cpu_pool_saturation_keeps_tokio_timer_overshoot_under_100ms` 为断言型实测，非估算）。
- 128 MiB 缓冲的 RSS 响应在单次采样窗口内可见；两源**按增量口径**对照，实测偏差 **1.00x**（门槛 `MAX_DEVIATION_FACTOR = 2`，超出则判 `CrossCheck::Suspicious` → `QualityState::Conflicted`，ADR-003 决策 C3）。因 2× 上限包不住并发噪声的「全量口径」已被否定：同二进制里其它测试挂住的 128 MiB 会把判定顶到 `ALLOCATOR_ABOVE_OS`，结果取决于执行顺序（代码注释里已记录该实测坑）。
- 并发预算的排队/拒绝切换未做吞吐曲线；相关基线另见 `docs/reports/baseline/`。

## 7. 已知限制

1. **Linux `/proc` 读取路径未在实机验证**：本机为 macOS，走 `getrusage` 且**只给峰值**（`current_bytes` 为 `None`）；Linux 分支另读 `/proc/self/statm` 第二字段（常驻页数 × 页大小）取当前值，`ru_maxrss` 单位也从字节变为 KB（由 `normalize_maxrss` 换算并有单位断言用例）。该分支有代码与条件编译，但缺 Linux 运行证据。登记为 R-27（并属于 R-26 单平台矩阵的一部分）。
2. **容器 cgroup v2 限额只读不校验**：读取 `memory.max`/`cpu.max` 已实现，但未在受限容器内实测拒绝点是否与 cgroup 一致。
3. 内存实测为**采样制**（准入时读一次），不覆盖任务运行中途的缓慢增长；持续监控属 P4 `JPA-07-008` 运行时治理范围。

## 8. 验收结论

**ACCEPTED**，并据此**关闭 R-15**。判定依据：真实 RSS / statvfs / fd 三类外部读数都有「实测与账面冲突时以实测为准」的负例支撑（§16.3「只验证正常路径」「Mock 替代真实格式」两条均被排除），且预算经服务层 `dispatch` 与 `doctor` 真实消费（集成路径），不是孤立的单元测试。
