# JPA-P1 首轮交付物清单

- **阶段**：P1 工程基础与产品骨架（目标版本 `0.2.0`，里程碑 M1）
- **执行日期**：2026-11-29（UTC 2026-11-28）
- **代码版本**：Git `37b6c806eb641675b36bd5acf86912371bff5d5e`（分支 `main`）+ 本轮未提交工作区改动
- **门禁归档**：`docs/reports/evidence/20261128T233344Z/`（11 步全 PASS，含 `summary.txt`）
- **文档定稿后复验**：`docs/reports/evidence/POST-DOCS-VERIFY.txt`（2026-11-28T23:45:52Z，clippy exit=0 + 主 workspace 196 passed，分布与最终轮逐行一致）
- **缺陷发现证据保留**：`docs/reports/evidence/20261128T233125Z/`（第 3 轮 FAIL，即 R-16 竞态缺陷的原始失败日志）
- **判定依据**：`JPA-09-005` §4.2 出口条件、`JPA-09-002` §16（验收规则）、§17.1（台账字段）

---

## 1. 交付物总表

| # | 交付物 | 位置 | 状态 |
|---|---|---|---|
| 1 | 根 Cargo workspace（9 crate） | `Cargo.toml`、`crates/{kernel,domain,contracts,application,task,security,audit,app-cli,app-desktop}` | 完成 |
| 2 | 工具链与本地等价门禁 | `rust-toolchain.toml`、`rustfmt.toml`、`clippy.toml`、`.cargo/config.toml`、`scripts/quality-gate.sh`、`.github/workflows/ci.yml` | 完成（CI 未实跑，见偏差 D-2） |
| 3 | kernel 基础类型 | `crates/kernel/src/{id,timestamp,duration,datasize,confidence,severity,provenance,source,version,paging}.rs` | 完成（79 单测） |
| 4 | 统一错误体系 + 退出码映射 | `crates/kernel/src/error.rs` | 完成（覆盖 §23.1 的 0..18 共 19 码） |
| 5 | 任务系统（含资源薄切片） | `crates/task/src/{core,manager,scheduler,resource,worker,persistence}.rs` | 完成（42 单测 + 3 隔离集成） |
| 6 | 配置 / 日志脱敏最小切片 | `crates/application/src/{config,telemetry}.rs` | 最小切片（IN_REVIEW） |
| 7 | 安全 / 审计壳 | `crates/security`（7 单测）、`crates/audit`（6 单测） | 最小切片（IN_REVIEW） |
| 8 | Application Service | `crates/application/src/{service,dto}.rs`、`crates/contracts/src/lib.rs` | 完成（20 + 3 单测） |
| 9 | CLI 入口 `jpa` | `crates/app-cli/src/` | 完成（4 parity 集成） |
| 10 | Desktop 入口 `jpa-desktop` | `crates/app-desktop/src/` | 完成（12 单测 + 6 离屏 + 2 隔离 + 2 parity） |
| 11 | 架构守护测试 | `crates/application/tests/architecture_guard.rs` | 完成（6 断言） |
| 12 | 端到端生命周期 + 恢复测试 | `crates/application/tests/task_lifecycle.rs` | 完成（4 用例） |
| 13 | POC-02 工程 + 报告 + ADR-003 | `poc/poc-02-jvm-environment`、`poc/reports/POC-02-实验报告.md`、`docs/adr/JPA-ADR-003-*.md` | **PASS_WITH_LIMITATIONS** |
| 14 | POC-06 工程 + 报告 + ADR-002 | `poc/poc-06-unified-event`、`poc/reports/POC-06-实验报告.md`、`docs/adr/JPA-ADR-002-*.md` | **PASS** |
| 15 | 工作包台账 | `docs/reports/JPA-P1-工作包台账.csv`（§17.1 全 14 字段 × 13 行） | 完成 |
| 16 | 验收证据（§16.2 八项） | `docs/reports/acceptance/WP-P1-{001,002,003,006,009,010,011}/README.md` | 完成（7 份） |
| 17 | Golden Dataset 登记（synthetic OTLP） | `tests/fixtures/INDEX.csv` 第 15 行 `GD-P20`、`tests/fixtures/README.md` §4.1 | 完成 |

**测试总量**：主 workspace **196 passed / 0 failed**；`poc/` 独立 workspace **28 passed / 0 failed**（poc-01 14、poc-02 7、poc-06 7）。

---

## 2. 出口条件（DoD）逐条判定

依据 `JPA-09-005` §4.2「出口条件（DoD）」原文五条。

### DoD-1 Desktop 与 CLI 独立运行，调用同一 Application Service（集成测试证明）—— **满足**

- 证据：`crates/app-cli/tests/parity.rs`（4 passed）与 `crates/app-desktop/tests/parity.rs`（2 passed）对同一演示场景断言 11 项业务计数（`ParityCounters`）与 DTO 摘要完全一致；两侧均只经 `ApplicationService` 公开方法访问能力。
- 佐证：`architecture_guard.rs::application_service_stays_entry_point_agnostic` 断言 `application` 不依赖 `clap`/`eframe`。

### DoD-2 创建任务 → 后台执行 → 进度展示 → 取消 → 状态持久化 → 重启恢复，全链路通过 —— **满足**

- 证据：`crates/application/tests/task_lifecycle.rs` 4 个用例，其中 `running_task_is_persisted_and_recovers_after_the_service_is_rebuilt` 走真实 `rusqlite`（bundled）写盘并在服务重建后恢复；`completed_tasks_are_not_rescanned_on_the_next_startup` 防重复扫描。
- 本轮为此路径修复了一处真实竞态缺陷（见偏差 D-6），修复后连续 40 轮压测 0 失败。

### DoD-3 CPU 密集任务不阻塞 Tokio 核心 Worker 与 UI（按 POC-01 方案落地并复测）—— **满足**

- 证据：`crates/task/tests/isolation.rs::cpu_pool_saturation_keeps_tokio_timer_overshoot_under_100ms`（阈值 100 ms，判定即 assert）；`crates/app-desktop/tests/isolation.rs::ui_frames_stay_responsive_while_the_cpu_pool_is_saturated`（帧间隔 p99 < 100 ms、最差帧 < 250 ms、末帧图元 > 0）。
- 落地方案沿用 POC-01 结论（专用 CPU Worker Pool + Blocking Pool 槽位隔离，`blocking_and_cpu_pools_do_not_share_slots`）。

### DoD-4 依赖方向符合 `JPA-09-003` §5，无循环依赖 —— **满足**

- 证据：`architecture_guard.rs` 6 个用例基于 `cargo metadata` 真实依赖边校验：9 crate 齐备、domain/kernel 不依赖基础设施与 UI、application 与入口无关、parser/analysis 不得反向触达入口、入口只依赖应用层、**内部依赖图无环**。

### DoD-5 全部 WP 达到 ACCEPTED —— **不满足（按裁定接受该不满足）**

- 7 个 WP（001/002/003/006/009/010/011）为 **ACCEPTED**；4 个 WP（004/005/007/008）交付最小可用切片，状态 **IN_REVIEW**、台账 `Status=IN_PROGRESS`、`Actual Finish=未完结`。
- 依据：`JPA-09-002` §16.3 不得判定 ACCEPTED 的情形 + §6 中 WP-P1-004/005/007/008 **未给出「验收标准」小节**（缺可判定的验收口径）。
- 结论：**本轮不判定 M1 达成**（与计划 §0 裁定一致）。

---

## 3. PoC 结论

### 3.1 POC-02 JVM 运行环境识别 —— `PASS_WITH_LIMITATIONS`

- §5.5 五条判定：C1 PASS、C2 PASS_WITH_LIMITATIONS、C3 PASS、C4 PASS、C5 PASS。
- 关键实测（最终轮，单轮 wall **18 360 ms**）：8 轮短生命周期 JVM 启停，PID 链 `25725→25741→25757→25773→25789→25811→25827→25843`，相邻启动间隔 `[615,618,614,612,610,623,612] ms`（最小 610）；本轮**未**真实观测到内核复用 PID；PID-only 键碰撞=true 而实例 ID 8/8 唯一。
- 身份精度缺陷实证：并发实例 `pid=25548 / 25550` 同秒启动，`Δ=38 ms ≤ 不确定半宽 ±119 ms` → 第二分量**只能作区分指纹、不得用于启动排序**（对齐 `JPA-02-011` §5.4 三态）。
- 环境漏检实证：`/usr/libexec/java_home -V` 已列出 3 个 JDK（含 Temurin 21 arm64，与上游文档「只列两个 x86_64 JDK 8」不符），但 Homebrew keg-only 的 `openjdk@21` 仍被漏检 → 漏检结论不变。
- 受限维度：docker CLI 存在但 daemon 未运行 → 容器维度按 `JPA-02-002` §21.1 记 `UNAVAILABLE`；不同用户启动的 JVM 未实测（不 sudo 提权，改用真实 root 进程 + 真实 `EACCES` 对照组验证判定分支）。
- 证据：`poc/reports/data/POC-02-*`（14 个文件，共 99 893 B），console 与 JSON 出自同一次进程执行。

### 3.2 POC-06 统一事件模型 —— `PASS`

- §9.5 五条全部 PASS（单轮 wall **1 199 ms**，**11 628** 条事件，全量枚举 1 352 µs）。
- 八类事件计数：CPU_SAMPLE 284 / ALLOCATION_SAMPLE 4118 / GC_EVENT 351 / THREAD_EVENT 6567 / METHOD_EVENT 15 / TRACE_SPAN 8 / JVM_INTERNAL_EVENT 122 / JFR_EVENT 163。
- 可追溯性：11 628 条全部命中，**文本源 file+byte range 379 条、二进制源 file+event index 11 249 条、失败 0**（逐字节 snippet 比对）。
- 时间语义：事件时间跨度 30 895 ms vs 采集时间跨度 417 ms（分字段，ns 精度可得 11 584/11 628）；跨尺度三态判定 494 956 对 = Mapped 461 736 + Indeterminate 33 220 + **Direct 0**。
- 关联：links 305 条（`method + confidence + evidence`，`jvm_instance_id=01a22482-a638-725a-b92e-d766ce48201a`，confidence 0.94）；unlinked 60 条按事件类型**互斥分区** `{GC_CYCLE: 34, SAFEPOINT: 8, THREAD: 17, TRACE_SPAN: 1}` 合计 60 并纳入判定条件。
- 证据：`poc/reports/data/POC-06-*`（10 个文件，共 711 010 B）。

---

## 4. 偏差与差异登记

| 编号 | 类别 | 内容 | 处置 |
|---|---|---|---|
| D-1 | 入口条件 | P1 入口「M0 达成」未满足：M0 DoD-1 要求 POC-01/02/03/06/07/08/11/15 全部完成，本轮仅补做 POC-02、POC-06 | 按裁定采**并行**；POC-03/04/05/07/08/11/15 在其绑定的 P2/P3 入口门禁（§24.1/§24.2）前完成 |
| D-2 | 门禁形态 | `git remote -v` 为空 → `.github/workflows/ci.yml` 无法本机实跑；跨平台矩阵（macOS/Linux/Windows）仅有定义 | 以 `scripts/quality-gate.sh --offline` 执行同一命令序列作为本地等价门禁并归档 |
| D-3 | 结构差异 | `JPA-07-006` §20.1 要求 9 个独立 task crate，`JPA-09-003` §4.2 清单只有单一 `task` | 采单 crate 六模块；不改规范，仅登记 |
| D-4 | 结构差异 | 计划 §4 拟按 §20.1 的 15 个文件名逐一建文件，实际类型聚合进 6 个模块文件 | 类型名与语义一致，文件粒度收敛；已写入 WP-P1-006 验收证据 §1 |
| D-5 | 模型增补 | ADR-002 的 `UnifiedEvent` 为 **9 字段**（`JPA-09-004` §9.3 八字段 + 增补 `jvm_instance_id`） | 走 ADR 记录增补理由；正式落 `crates/contracts` 归 WP-P2-001 |
| D-6 | **本轮缺陷修复** | `task.complete()` 先写进度后校验状态边 → 并发取消场景下污染终态记录（`total_units=Some(1)`、`stage="COMPLETED"`），触发 `task_lifecycle` 偶发失败；FAIL 归档 `20261128T233125Z` | 改为先过状态机再写进度；`report_progress()` 增终态守卫；新增回归用例 `terminal_record_rejects_late_progress_and_completion`；40 轮压测 0 失败 |
| D-7 | **本轮缺陷修复** | POC-06 C5 证据文案把可重叠反例当分区相加（写 54 实为 60）且漏计 SAFEPOINT 一类 | 引入按 `event_type` 的互斥分区 + `partition_total == unlinked.len()` 判定条件；教训写入报告 §8.7 与 ADR-002 §7 |
| D-8 | 数据合规 | `JPA-09-004` §9.2 的 TRACE_SPAN 在本机无真实采集手段（无 OTLP 导出器） | 手写 `GD-P20` synthetic 样本，三处声明 `synthetic`/`self-generated`，不进 Golden 验收集，仅作模型可行性 |
| D-9 | 排期口径 | `JPA-09-005` §4.2 未给 P1 绝对日期（仅「迭代参考 2~3 个迭代，非承诺工期」） | 台账 `Planned Start/Finish` 采用相对排期 `P1-D1..P1-D5`；`Actual` 取 2026-11-29 |
| D-10 | 位置差异 | 计划 §6 称 `ProgressSink` 定义在 `application`，实际落在 `crates/contracts/src/lib.rs:83` | 使两入口共用订阅契约而不触达应用内部；依赖方向仍满足 §4.2.1（架构守护用例覆盖） |
| D-11 | 上游文档 | `java_home -V` 实际列出 3 个 JDK（含 Temurin 21 arm64），与 POC-02 上游假设的「两个 x86_64 JDK 8」不符 | 按实测记录，漏检结论不变 |
| D-12 | 未判定项 | 本轮不判定 M1、不做 POC-03/04/05/07/08/11/15、不建 `storage/query/parser-*`；`task` 的 SQLite 持久化是 DoD-2 最小实现 | 正式存储归 WP-P2-007 |
| D-13 | 工程量估计 | 计划 §11 预计新增 3 000~4 500 行 Rust；实测 `crates/` 共 **17 293 行**、`poc-02` + `poc-06` 共 **8 051 行**（含注释与测试） | 偏差来源于每个规范条目对应的边界/反例用例与注释密度；不影响交付范围，仅说明原估计偏低 |

**其他已知限制（未构成缺陷）**：真实 RSS 计量未落地（R-15 开放）；PoC 证据文件含用户主目录路径（docker socket、`-cp /Users/…`），对外发布前需脱敏；`~/.cargo/config` deprecated 警告出现在 console 首行。

---

## 5. 下一轮（P1 收口 + P2 入口）清单

1. WP-P1-004 配置管理补全：配置项文档化 + 完整校验层 + 迁移钩子覆盖真实旧版本 → 争取 ACCEPTED。
2. WP-P1-005 日志系统补全：分级落盘策略、保留策略、脱敏规则可扩展化、错误码关联。
3. WP-P1-007 资源管理补全：`GlobalAllocator` 真实 RSS 计量、预算强制与背压（关闭 R-15）。
4. WP-P1-008 安全/审计补全：真实策略引擎与审批流、审计不可篡改校验（关闭 §16.1 相关未满足项）。
5. 构建耗时基线 + CLI 端到端耗时基线 + kernel 类型微基准（本轮 3 处「未计量」）。
6. POC-03/07（P2 入口门禁）与 POC-06 结论在 `crates/contracts` 的正式落地（WP-P2-001）。
7. 证据脱敏与门禁归档脚本改进：PoC console 去用户主目录、`quality-gate.sh` 增加归档目录索引页。
8. 追溯矩阵 P2 行与 `TC-{WP编号}-n` 继续回填（本轮已完成 P1 行）。

---

## 6. 复现方式

```bash
# 11 步本地等价门禁（全程 --offline）
bash scripts/quality-gate.sh --offline

# 分项
cargo test --offline --workspace --all-features                                   # 196 passed
cargo test --offline --manifest-path poc/Cargo.toml --workspace                   # 28 passed
cargo run --offline --release --manifest-path poc/Cargo.toml -p poc-02-jvm-environment
cargo run --offline --release --manifest-path poc/Cargo.toml -p poc-06-unified-event
```

复跑门禁会刷新 POC-02/POC-06 的逐轮变动数值（wall 耗时、PID 链、Δ/半宽实测值）；本文与 POC 报告/ADR 中的数值均按最终轮 `20261128T233344Z` 口径书写，**若重跑需同步重做数值对齐**（本轮因此不再重跑，仅以 `POST-DOCS-VERIFY.txt` 复验代码层无回归）。

git 提交按 `JPA-09-005` §四约定，仍需用户明确要求，本轮未提交。
