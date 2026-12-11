# WP-P3-002 解析任务编排 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §8 `JPA-WP-P3-002`（解析任务创建、进度、取消、错误恢复和结果登记）为准，本轮细化到：排队与 worker 投递、部分完成与失败的区分、中断链记录、CLI 可观察出口。规范来源 `JPA-07-006`、`JPA-04-001` §12、ADR-001（执行模型）。

## 1. 代码版本

Git `25ce913`（main）+ Stage B 未提交工作区改动。workspace `0.5.0`。实现位于 `crates/task/src/{manager,worker,repository}.rs`（任务态机与 worker 投递）、`crates/application/src/service.rs`（把解析任务接到导入链路）、`crates/app-cli/src/main.rs` 的 `data` 命令组（`import` / `inspect`）。

## 2. 构建结果

唯一 Stage B 门禁轮 `docs/reports/evidence/20261201T095850Z/`：主 workspace `fmt/check/clippy -D warnings/test/release` 全 PASS；`jpa_task` lib **67 passed**、`tests/parse_task.rs` **11 passed**、`tests/resource_budget.rs` 7、`tests/isolation.rs` 3、`tests/transition_history.rs` 6、`app-cli/tests/data_commands.rs` 13。全库定稿 **1 403 passed / 74 目标 / 3 ignored / 0 failed**。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 任务类型 | `TaskType::Parsing`（**复用 `crates/task/src/core.rs:28` 的既有变体，未新增 `TaskType::Parse`** ⇒ 清单 **D-50**）；钉住它的断言在 `parse_task.rs:186`（`is_resumable()`）与 `:195`（`label() == "PARSING"`） | 解析任务走 `jpa-task` 同一套状态机而不是另开一套编号；`is_resumable()` 与 `label()` 都是该变体的属性，因此「接进去」是可断言的而不是只改了调用方 |
| 编排契约 | `progress_of_a_parse_task_reaches_the_sink_in_order`、`a_parse_task_is_resumable_and_defaults_to_checkpoint_recovery`、`a_terminal_parse_task_is_not_rescanned_by_recovery` | 进度按序到达 sink；默认可恢复且恢复走 checkpoint；终态任务不被重扫（重复恢复会二次写库） |
| 不造数 | `a_parse_task_with_unknown_total_does_not_fabricate_a_percentage`、`a_task_without_a_checkpoint_is_restarted_not_fabricated`、`an_unrecoverable_task_is_abandoned_and_marked_failed` | 总量未知时不猜百分比；无 checkpoint 就重跑而不是编一个续点；不可恢复一律显式 FAILED |
| 取消竞态 | `cancelling_reaches_the_worker_through_the_shared_flag`、`a_cancelled_parse_task_refuses_late_progress`、`a_cancel_after_the_final_progress_report_does_not_keep_100_percent`、`a_cancel_keeps_partial_progress_as_reported` | 取消穿到 worker；取消后迟到的进度被拒；**最后一次进度上报之后取消不得留下 100%**（R-29 第五例，⇒ 清单 D-37） |
| 失败与重试 | `a_partial_task_does_not_enter_the_retry_pool`、`partial_results_are_reported_as_partial_and_survive_persistence`、`recovery_requeues_from_checkpoint_and_records_the_interrupt_chain` | PARTIAL ≠ FAILED，不进重试池；部分结果跨持久化存活；恢复记录完整中断链 |
| CLI 出口 | `the_command_level_budget_is_reported_as_exhaustion_not_a_contradiction`（`import_service.rs`）、`a_budget_below_the_input_exits_ten_before_any_copy`、`an_unreadable_input_exits_seven_rather_than_zero_records`、`workspace_identity_survives_across_processes`、`ephemeral_mode_refuses_data_import_with_an_actionable_reason` | 预算耗尽是一个独立可解释状态而不是自相矛盾；退出码在 CLI 与 service 层同源；跨进程工作区身份一致 |

## 4. 测试数据版本

任务侧用例不依赖外部样本，用 `MemorySink` + 受控 fake 作业；凡涉及真实解析产物的编排（`crates/data-access/tests/import_pipeline.rs` 16 用例与 `crates/application/tests/import_e2e.rs` 9 用例——写全 crate 是因为 `crates/data-access/src/import_pipeline.rs` 是同名的**实现模块**而非测试目标，⇒ 同一口径见清单 **D-51**）都直接读 `tests/fixtures/INDEX.csv` 登记的 GD-001/GD-S/GD-V 真实样本，`verify.sh --index` 170 条断言全绿。合成夹具仅在 `native/synth.rs` 里用于构造损坏结构，且用例名显式说明其用途。

## 5. 测试环境

Darwin 26.6.2 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`。任务调度跑在 ADR-001 的专用线程池上（CPU 池与 I/O 池分离），`tests/isolation.rs` 验证两类池互不阻塞。**macOS 不支持绑核**，故并发相关结论只声明「相对顺序」与「终态一致」，不声明墙钟时序。

## 6. 性能数据

无独立基准，理由与本包性质一致：编排层的可测量是调度开销而非吞吐，且 POC-08 已给出「并行度默认值在 I/O 受限路径上是净损失」的结论（8 worker 比 1 worker 慢 1.7× 却烧 12× CPU 秒，⇒ R-32）。**本轮没有把 worker 数从 `num_cpus` 改成自适应**——该项在 §7 明确列为未完成，不得用 POC-08 的结论冒充产品默认值。

可用量级取自同轮测试日志：`tests/parse_task.rs` 11 用例合计 0.00 s（纯内存 sink + 受控作业）、`tests/resource_budget.rs` 7 用例 0.03 s、`app-cli/tests/data_commands.rs` 13 用例 2.60 s（含真实子进程往返）。这些数只说明「编排层本身不是热点」，不构成性能指标。

## 7. 已知限制

1. **R-32 未在本包关闭**：worker 数仍取默认值，背压式自适应 + I/O 受限检测留下一轮。本包交付的是编排契约与状态语义，不是调度定参。
2. **恢复是「重跑 + 复用 checkpoint」而非断点续解码**：解析器本身不支持从任意字节偏移续跑（JFR chunk 边界可以，文本行边界未实现游标持久化）。
3. **进度粒度是批次级**：`progress_of_a_parse_task_reaches_the_sink_in_order` 钉的是顺序，不保证百分比的单调递增上界（除取消场景外）。
4. 时间敏感断言已按 R-29 的处置改写为结构不变式，但**该风险仍开放**——全库并行下的偶发 SIGKILL 属环境性，本机无法根除。
5. **JDK 8 臂声明（计划 §6 硬要求 ⇒ R-38 / D-52）**：真实产物编排读 GD-001 / GD-S / **GD-V1~V6**，此中的 GD-V1 / GD-V2 目录名为 `jdk8-darwin-x86_64`（经 Rosetta 采集），故本包的**时序类观察不代表真实 x86 硬件行为**；而状态机、取消与恢复契约本身与硬件无关，不依赖该臂的计时。

## 8. 验收结论

**ACCEPTED**。判定关键在 §16.1 第 5 条与 §16.3 第 5/6 条：取消、超预算、不可恢复、部分完成四类非正常路径都有落库/落盘的终态断言，且「未知总量不猜百分比」「取消后不留 100%」「PARTIAL 不进重试池」三条是直接对抗静默假象的。**§7 第 1 条是本包刻意留下的口子**：调度默认值属于性能口径变更，须在真实负载上定参，不以「契约已完备」冒充「默认值已优化」。
