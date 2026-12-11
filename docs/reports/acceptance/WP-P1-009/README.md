# WP-P1-009 CLI 入口 —— 验收证据

依据 `JPA-09-002` §16.2；范围 `JPA-09-005` §4.2 WP-P1-009（一级命令子集 `version / doctor / config / task / report`）。

## 1. 代码版本

Git `37b6c80` + 未提交工作区改动。实现位于 `crates/app-cli/src/`（package `jpa-app-cli`，binary `jpa`）。

## 2. 构建结果

`check / clippy -D warnings / build --release` PASS；release 产物 `target/release/jpa` 可执行（`docs/reports/evidence/20261128T233344Z/0{2,3,5}-*.log`）。

## 3. 测试报告

`crates/app-cli/tests/parity.rs` **4 passed / 0 failed**：

| 用例 | 断言内容 |
|---|---|
| `cli_scenario_is_reproducible_and_matches_the_shared_baseline` | 演示场景可复现，且命中双入口共享基线（DoD1） |
| `cli_cancellation_scenario_is_deterministic_and_exits_14` | 取消场景计数确定，退出码 = 14 |
| `usage_and_capability_failures_use_the_mapped_exit_codes` | 用法错误/能力不足走映射表而非任意码值 |
| `version_and_json_flag_keep_stdout_and_stderr_separated` | `--json` 下 stdout 只含一个 JSON 文档，诊断走 stderr |

另有 `jpa` bin 的单元测试 0 项（逻辑集中在 `main.rs` 之上的 `application` 层，避免入口重复实现）。

## 4. 测试数据版本

- 一级命令子集按 `JPA-09-005` §4.2 WP-P1-009；`config` 二级为 `show/get/set/validate/path`，`report` 二级含 `task`
- 退出码全部来自 WP-P1-003 的 `ErrorKind → ExitCode` 映射表（`JPA-06-002` §23.1 的 0..18），CLI 内无手写码值
- 演示入口 `jpa task submit --type demo --cpu-busy N --cancel-after T`

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；clap 4（derive）；`cargo test --offline -p jpa-app-cli --all-features`。测试通过 `--data-dir` 指向临时目录，不读写用户 `~/.jpa`。

## 6. 性能数据

未做 CLI 端到端耗时基线（登记为已知限制）。旁证：`parity.rs` 4 项 finished in 1.04 s，其中含一次完整演示场景执行。

## 7. 已知限制

1. 仅交付 §4.2 的一级命令子集，`analyze / datasource / report` 的完整导出能力属 P2/P3。
2. `--json` schema 未固化版本号，输出结构变化时缺少显式契约（建议 P2 与 `contracts` 一并定版）。
3. 未做跨终端宽度/管道下的排版适配测试。

## 8. 验收结论

**ACCEPTED**。验收标准「命令行入口可完成核心场景（提交任务、查询状态、取消、导出基础报告）」由 `parity.rs` 真实进程内执行 + 退出码断言实证；且与 Desktop 入口对同一用例断言业务计数与 DTO 摘要完全一致，满足 DoD1 的双入口一致性要求。
