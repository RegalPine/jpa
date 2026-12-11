# POC-01 实验报告：Rust 工程与执行模型验证

> 依据 `JPA-09-004《技术验证与 PoC 计划》.md` §4 执行，报告结构遵循 §22.1，结论分类遵循 §22.2，证据清单遵循 §22.3。

## 1. 基本信息

| 项目 | 内容 |
|---|---|
| PoC ID | POC-01 |
| 实验名称 | Rust 工程与执行模型验证 |
| 规范依据 | JPA-09-004 §4（§4.1 目标 / §4.3 内容 / §4.4 负载 / §4.5 指标 / §4.6 通过条件 / §4.7 失败处理） |
| 执行版本 | git `729885f`（`729885fb941ca5ded9399d8f9ae63dcb735f5b7d`），release 构建 |
| 执行时间 | 2026-11-28 21:59（本地时区 +0800），单次完整运行 wall=3796 ms + 2291 ms + 2×~2.1 s |
| 负责人 | 架构/执行模型方向（首轮 PoC 执行人） |
| 工程位置 | `poc/poc-01-execution-model/`（Cargo Workspace `poc/` 首个成员） |
| 结论 | **PASS**（详见 §15） |

## 2. 技术假设

对应 JPA-09-004 §4.2，逐条给出验证方式与验证结果：

| 编号 | 技术假设 | 验证方式 | 结果 |
|---|---|---|---|
| A1 | Tokio 适合异步任务协调 | 100 个 `tokio::fs` 异步 I/O 任务 + 定时探针，对照 CPU 任务落点变化时的调度延迟/定时唤醒超出量 | 成立。隔离组异步 I/O 100/100 完成，定时唤醒超出 p99=2.57 ms |
| A2 | CPU 密集型工作可以通过独立 Worker Pool 隔离 | 对照组 A（CPU 任务跑在 Tokio 内）与实验组 B（CPU 任务跑在专用线程池）对照 | 成立，且为必要条件。对照组超出 p99=924.92 ms，实验组 2.57 ms，改善约 360× |
| A3 | Rust 所有权模型有助于控制大型数据处理中的内存安全 | 有界 Channel + held 字节记账 + 取消/中止路径的资源收敛校验 | 成立。两段流水线收尾残留均为 0 B，池残留 pending/running=0/0，`cargo clippy -D warnings` 无遗留 |
| A4 | Workspace 可以支持独立模块构建和测试 | `poc/` workspace + 独立 member + `cargo test -p poc-01-execution-model` | 成立。`cargo fmt --all --check`、`cargo clippy --release --all-targets -D warnings`、14 项单元测试均通过 |

补充假设（本轮新增，非 §4.2 原文）：

| 编号 | 假设 | 结果 |
|---|---|---|
| A5 | Desktop 与 CLI 可共用同一 Application Service，仅注入不同 `ProgressSink` | 成立，见 §10 共用服务验证（11 项业务计数完全一致） |

## 3. 实验目标

对应 JPA-09-004 §4.1，确认 Rust 能够承担以下六类工作，本 PoC 以“混合负载下的执行模型可隔离、可控、可取消”为总目标：

1. 多源数据解析 —— 本轮以异步文件读取（`tokio::fs`）与分批数据块校验和（checksum）作为解析负载替身，验证解析类任务可在异步通道中并发推进且不丢失一致性（校验和可复现）。
2. 高并发 I/O —— 100 个异步 I/O 任务（各 128 KB）+ 5 个阻塞 I/O 任务（各 1 MB）在同一 runtime 下混合运行。
3. CPU 密集型分析 —— 10 个 CPU 密集作业，单作业校准到约 1000 ms（625,000,000 次迭代）。
4. 大规模数据处理 —— 200 批 × 256 KB 的分批流水线（P1 背压段 + P2 预算段）。
5. 任务取消与恢复 —— 20 个长任务分四类（Token 8 / Abort 4 / Timeout 4 / Normal 4），另有末尾 2 个 CPU 池作业取消。
6. Desktop 与 CLI 共用业务能力 —— 同一 `app_service::run()` 入口注入 `CliSink` / `DesktopSink`。

## 4. 实验环境

环境指纹由 `metrics::env_fingerprint()` 在运行时采集，原文见 `poc/reports/data/POC-01-summary.txt`。

| 项 | 值 |
|---|---|
| 操作系统 | macOS（ProductVersion 26.6.2，BuildVersion 25G83） |
| CPU | Apple M1 |
| 逻辑核心 | 8（物理核心 8） |
| 架构 | aarch64（family=unix） |
| Rust 工具链 | rustc 1.99.1 (58cf8f9c3 2026-10-13)，cargo 1.99.1 (5f94df478 2026-08-27) |
| `rust-toolchain.toml` | `stable` |
| 依赖 | tokio 1.54.1（features：`rt-multi-thread`/`time`/`fs`/`sync`/`macros`/`net`/`rt`）、libc 0.2（仅用于 `getrusage`） |
| 构建类型 | release（`opt-level` 默认，无 LTO，无 debug assertion） |
| 代码版本 | git `729885f` |
| 运行时配置 | Tokio `worker_threads=4`、CPU Pool `threads=4`、有界队列 `capacity=8`、内存预算 `1.25 MB` |

> 说明：Tokio 核心 Worker 特意压到 4（少于 8 逻辑核），使 CPU 作业能与异步任务形成明确的资源争抢，符合 §4.4 的隔离验证意图。

## 5. 实验数据

数据来源与规模：

| 数据集 | 内容 | 生成方式 |
|---|---|---|
| 异步 I/O 输入 | 100 个文件 × 128 KB（合计 12.5 MB） | 运行前由程序在临时目录写入确定性内容（LCG 伪随机，种子固定），读取后累计校验和 |
| 阻塞 I/O 输入 | 5 个文件 × 1 MB（合计 15.0 MB） | 同上，走 `tokio::task::spawn_blocking` 的同步 `std::fs` |
| 分批数据 | 200 批 × 256 KB（每段流水线各 200 批） | 内存内生成，按 `PipelineSpec` 投递到 `mpsc::channel(cap=8)` |
| CPU 负载 | 10 个作业 × 625,000,000 次迭代 | `metrics::heavy_work()` 确定性混合运算，每 4096 次检查取消标志 |
| 探针样本 | 对照组 58 个、实验组 83 个（间隔 25 ms） | `probe_loop` 采样 spawn-to-poll 延迟与 timer overshoot |
| 取消样本 | 每组 14 个 | Token/Abort/Timeout + CPU 池作业取消 |

原始样本序列（全部数值样本，未做平滑或剔除）已落盘：

- `poc/reports/data/POC-01-naive-runtime.txt`（2222 B）：含 `probe_samples_ms`、`overshoot_samples_ms`、`cancel_samples_ms` 全序列
- `poc/reports/data/POC-01-isolated-pool.txt`（2530 B）：同上 + 池统计
- `poc/reports/data/POC-01-minimal-cli.txt`（2353 B）、`POC-01-minimal-desktop.txt`（2355 B）
- `poc/reports/data/POC-01-summary.txt`（1146 B）：环境指纹 + 五条判定明细 + 前端事件送达数
- `poc/reports/data/POC-01-console.txt`（4327 B）：本轮完整控制台输出（EXIT=0）

完整控制台日志同时保留于仓库内 `poc/reports/data/POC-01-console.txt`（不依赖 `/tmp` 临时文件；扩展名用 `.txt` 而非 `.log`，避免被仓库 `.gitignore` 的 `*.log` 规则排除）。

### 5.1 复验运行

同一命令于 22:34 再跑一次（`poc/reports/data/POC-01-recheck-2234.txt`，EXIT=0），五条 §4.6 条件再次全部 PASS，数值浮动在同一个量级：

| 指标 | 首轮（本报告引用） | 复验 |
|---|---|---|
| 隔离组超出 p50/p99/max (ms) | 1.4 / 2.6 / 2.6 | 1.2 / 1.9 / 2.1 |
| 对照组超出 p50/p99/max (ms) | 1.5 / 924.9 / 2146.2 | 1.2 / 897.2 / 2083.0 |
| 背压拦截次数（P1） | 287 | 307 |
| 排队取消响应 max (ms) | 677 | 612 |
| 内存预算峰值 | 1.25 MB（= 上限） | 1.25 MB（= 上限） |

本报告正文数值统一引用首轮运行结果（以保持与五份基线证据文件严格对应）；复验日志作为可重现性证据单独保存。

## 6. 实验方法

### 6.1 工程设计

```
poc/
├── Cargo.toml                     # workspace
├── rust-toolchain.toml            # stable
└── poc-01-execution-model/
    ├── Cargo.toml
    └── src/
        ├── main.rs        (450 行)  CLI 入口、校准、§4.6 判定、证据落盘
        ├── app_service.rs (1343 行) 共享 Application Service + 混合负载编排
        ├── cpu_pool.rs    (323 行)  独立 CPU Worker Pool（Mutex<VecDeque> + Condvar）
        ├── cancel.rs      (108 行)  协作式 CancellationToken（AtomicBool + Notify）
        └── metrics.rs     (277 行)  getrusage 采样、分位数、LCG、环境指纹
```

对应 §4.3 九项实验内容的实现位置：

| §4.3 项 | 实现 | 位置 |
|---|---|---|
| 1 最小 Cargo Workspace | workspace + 单 member，后续 PoC 递增 member | `poc/Cargo.toml` |
| 2 Tokio 异步任务 | `Builder::new_multi_thread().worker_threads(4)`，`tokio::fs` 读 100 文件 | `main.rs::build_runtime`、`app_service.rs` async-io 阶段 |
| 3 独立 CPU Worker Pool | 4 个 OS 线程 + 有界队列(32) + Condvar，与 runtime 零共享 | `cpu_pool.rs::CpuPool` |
| 4 Blocking I/O 隔离 | 5 个 1 MB 同步读经 `spawn_blocking`，不占核心 worker | `app_service.rs` blocking 阶段 |
| 5 有界 Channel | `tokio::sync::mpsc::channel(8)` + `try_send` 计数背压 | `app_service.rs::run_pipeline` |
| 6 任务取消 | `CancellationToken` + `AbortHandle` + `tokio::time::timeout` + 池作业 cancel 标志 | `cancel.rs`、`cpu_pool.rs::JobHandle` |
| 7 任务进度 | `ProgressSink` trait + 单调 `done` 计数 + 阶段标签 | `app_service.rs::Progress` |
| 8 内存预算 | held 字节记账，`held + batch > budget` 即停止投递（降级） | `app_service.rs::run_pipeline` |
| 9 Desktop/CLI 共用服务 | 同一 `run()`，注入 `CliSink` / `DesktopSink` | `app_service.rs`、`main.rs` 共用服务验证段 |

### 6.2 度量方法（关键设计决策）

**Worker 饥饿度量**：§4.5 要求测量“Worker 饥饿”。首轮采用 spawn-to-poll 延迟（探针任务从 `spawn` 到首次被 `poll` 的时间），但实测无效——同一 worker 的 LIFO slot 会立即执行刚 `spawn` 的任务，对照组 p95 仍只有 0.01 ms，无法反映饥饿。

因此改为以**定时唤醒超出量（timer overshoot）**为主指标：

```text
overshoot = 实际唤醒时刻 - (登记时刻 + interval)
```

`tokio::time::sleep` 依赖 runtime 的定时器驱动，只有 worker 被 CPU 任务长期占死时才会显著晚于预定时刻唤醒，因此对“worker 被占满”高度敏感。spawn-to-poll 保留为辅助指标。

判定阈值取 `starvation_threshold_ms = 100 ms`，统计超过阈值的样本数 `overshoot_starved`；分位数用线性插值（p50/p95/p99/max）。

**CPU 利用率与内存峰值**：`libc::getrusage(RUSAGE_SELF)` 取 `ru_utime`/`ru_stime`/`ru_maxrss`。macOS 的 `ru_maxrss` 单位为字节，Linux 为 KB，代码用 `cfg` 分支换算（`metrics.rs::sample_resources`）。平均占用核数 = (user_ms + sys_ms) / wall_ms。

**校准**：`calibrate_iters(20_000_000, 100)` 先测 20M 迭代基线耗时，再折算到单作业目标 ~1000 ms，避免跨机器负载规模失真。本次机器得到 62,500,000 × 10 = 625,000,000 迭代/作业。

### 6.3 执行命令

```bash
# 构建 + 静态检查 + 单元测试
cd poc
cargo fmt --all --check
cargo clippy --release --all-targets -- -D warnings
cargo test --release -p poc-01-execution-model

# 执行实验（写入证据文件到 poc/reports/data/）
cargo run --release -p poc-01-execution-model 2>&1 | tee /tmp/poc01-run.log

# 快速冒烟（缩短异步规模，保留饥饿触发条件）
cargo run --release -p poc-01-execution-model -- --quick
```

程序自身即为可复现的执行脚本，退出码 0 表示五条 §4.6 通过条件全部满足。

## 7. 实验参数

`LoadProfile::standard()`（§4.4 初始实验参数，不代表产品并发能力承诺）：

| 参数 | 值 | 说明 |
|---|---|---|
| `async_io_tasks` | 100 | §4.4 第 1 项 |
| `cpu_tasks` | 10 | §4.4 第 2 项 |
| `blocking_tasks` | 5 | §4.4 第 3 项 |
| `batches` / `batch_bytes` | 200 / 256 KB | §4.4 第 4 项，大规模数据分批 |
| `channel_cap` | 8 | 有界队列容量（cap × batch = 2 MB 理论占用） |
| `memory_budget_bytes` | 1280 KB（1.25 MB） | 刻意低于队列理论占用，验证护栏先于队列极限生效 |
| `long_tasks` | 20（Token 8 / Abort 4 / Timeout 4 / Normal 4） | §4.4 第 5 项，随机取消与超时 |
| `runtime_workers` | 4 | Tokio 核心 worker |
| `cpu_pool_threads` / `cpu_queue_cap` | 4 / 32 | 专用线程池 |
| `probe_interval` | 25 ms | 探针采样间隔 |
| `cancel_after` / `timeout_after` / `long_task_duration` | 1500 / 2000 / 8000 ms | 取消、超时、长任务时长 |
| `async_io_file_bytes` / `blocking_file_bytes` | 128 KB / 1 MB | 单任务 I/O 规模 |
| `chunk_iters` | 625,000,000 | 校准所得，单 CPU 作业 ≈ 1000 ms |
| `starvation_threshold_ms` | 100.0 | 饥饿判定阈值 |

`LoadProfile::minimal()`（共用服务验证）：20 异步 I/O / 2 CPU / 1 阻塞 / 40 批 / cap 4 / 预算 512 KB / 4 长任务（1/1/1/1），其余同上。

流水线分为两段顺序执行，避免内存预算护栏与背压测试互相干扰：

- **P1（背压段）**：预算放宽到 `batch_bytes × batches`（50 MB），只考察有界队列的 `try_send` 拒绝与等待。
- **P2（预算段）**：预算收紧到 `memory_budget_bytes`（1.25 MB），只考察超预算时的安全停止。

## 8. 实验结果

### 8.1 对照组 A vs 实验组 B（核心对照）

| 指标 | A 对照组（CPU 跑在 Tokio） | B 实验组（CPU 跑在独立池） | 变化 |
|---|---|---|---|
| 总时长 wall | 3796 ms | 2291 ms | −39.7% |
| 定时唤醒超出 p50 | 1.506 ms | 1.420 ms | 基本持平 |
| 定时唤醒超出 p95 | 3.098 ms | 2.115 ms | −31.7% |
| **定时唤醒超出 p99** | **924.923 ms** | **2.571 ms** | **−99.7%（≈360×）** |
| **定时唤醒超出 max** | **2146.224 ms** | **2.599 ms** | **−99.9%（≈826×）** |
| 超阈值(>100 ms)样本数 | 1 | 0 | 饥饿消失 |
| 探针 spawn-to-poll p99 | 0.010 ms | 0.017 ms | 辅助指标，不敏感 |
| 取消响应 p50 | 2164.10 ms | 2.70 ms | −99.9% |
| 取消响应 max | 2164.10 ms | 677.44 ms | 见 §12 已知限制 L1 |
| 异步 I/O 完成 | 100/100（12.50 MB） | 100/100（12.50 MB） | 一致 |
| 阻塞 I/O 完成 | 5（15.00 MB） | 5（15.00 MB） | 一致 |
| CPU 作业完成 | 10（10729 ms） | 8 完成 + 2 取消（8719 ms） | B 组主动取消 2 个 |
| CPU 入队等待 p95 | n/a（无池） | 2178.08 ms | 4 worker / 10 作业的正常排队 |
| 平均占用核数 | 2.836 | 3.845 | +35.6% |
| 峰值 RSS | 33.06 MB | 36.55 MB | +3.5 MB（4 个额外 OS 线程栈） |
| 进度上报/送达 | 16 / 16 | 22 / 22 | 无丢失 |
| 进度非单调 | 0 | 0 | 单调 |
| 任务异常 | 0 | 0 | 无 panic/JoinError |

关键结论：**在单一 Tokio runtime 上直接跑 CPU 密集任务会让定时唤醒出现秒级（2146 ms）延迟，隔离到专用线程池后同一指标稳定在 2.6 ms 以内**。这正是 §4.6 第 1 条要否证/证实的现象。

### 8.2 有界 Channel 背压（§4.6 第 2 条）

| 项 | P1 背压段 | P2 预算段 |
|---|---|---|
| 请求批次 | 200 | 200 |
| 实际生产 | 200 | 5 |
| 实际消费 | 200 | 5 |
| 背压次数（`try_send` 满） | 287 | 0 |
| 预算拦截次数 | 0 | 1 |
| held 峰值 | 2.50 MB（= cap 8 × 256 KB + 在途） | 1.25 MB（= 预算上限） |
| 收尾残留 | 0 B | 0 B |
| 校验和 | 15501350286454898337 | — |

P1 的 287 次背压全部由 `send().await` 让路消化，生产=消费=请求数，说明队列限流有效且无数据丢失；两组（Naive/Isolated）P1 校验和完全相同（15501350286454898337），证明执行位置不影响处理结果。

### 8.3 取消与泄漏（§4.6 第 3 条）

| 项 | 值（两组一致） |
|---|---|
| 长任务 完成/协作取消/中止/超时 | 4 / 8 / 4 / 4（合计 20） |
| 池 completed / cancelled_in_queue / cancelled_running | 8 / 2 / 0 |
| 池收尾 pending / running / rejected | 0 / 0 / 0 |
| 流水线 held_end_bytes | 0 B（两段） |
| `task_failures` | 0 |
| 取消响应样本（B 组，ms） | 1.269, 2.534, 2.536, 2.536, 2.684, 2.700, 2.701, 2.701, 3.004, 3.007, 3.007, 3.008, 677.438, 677.442 |

12/14 的取消在 3 ms 内响应；2 个 677 ms 样本来自“仍在队列中等待槽位的 CPU 作业”，其取消标志被立即置位但 `wait(timeout)` 需等该作业被出队确认为丢弃（见 §12 L1）。

### 8.4 内存预算（§4.6 第 4 条）

P2 段预算 1.25 MB，第 6 批投递前检测到 `held + batch_bytes > budget`，拦截 1 次并停止生产；已生产的 5 批全部被消费，held 峰值恰好被压在 1.25 MB（未超预算），收尾 0 B。表现为“安全停止 + 已受理部分正常完成”，无 OOM、无泄漏、无 panic。

### 8.5 Desktop / CLI 共用服务（§4.6 第 5 条）

`minimal` 负载下同一 `app_service::run()` 的输出对照（11 项业务字段全等）：

| 字段 | CLI | Desktop |
|---|---|---|
| `io_checksum` | 12096223567187796667 | 12096223567187796667 |
| `p1_checksum` | 17936595385976529056 | 17936595385976529056 |
| `p1_produced` / `p1_consumed` | 40 / 40 | 40 / 40 |
| `async_io_completed` / `async_io_expected` | 20 / 20 | 20 / 20 |
| `long_completed` / `long_cancelled` / `long_aborted` / `long_timed_out` | 1 / 1 / 1 / 1 | 1 / 1 / 1 / 1 |
| `task_failures` | 0 | 0 |

业务计数一致 = **true**。前端表现差异（属于展示层设计，不是业务差异）：

- CLI 每秒节流：运行 2127 ms 打印 3 行进度。
- Desktop 逐事件推送：收到 20 个事件。
- 100 ms 采样窗口内可见阶段序列不同：`cli=cancel` / `desktop=async-io>cancel`。

## 9. 性能数据

汇总（B 实验组，标准负载）：

| 维度 | 数值 |
|---|---|
| 任务吞吐 | 535 个调度单元（100 异步 + 10 CPU + 5 阻塞 + 400 批次 + 20 长任务）在 2291 ms 内完成，≈ 233 units/s |
| I/O 吞吐 | 异步 12.50 MB + 阻塞 15.00 MB = 27.50 MB / 2.291 s ≈ 12.0 MB/s（本地 APFS，PoC 规模不具带宽意义） |
| CPU 有效算力 | CPU 作业累计 8719 ms / wall 2291 ms，4 个专用 worker 满负荷 |
| 进程 CPU 时间 | user 8658.0 ms + sys 150.1 ms = 8808.1 ms，平均占用 3.845 核 |
| 系统态占比 | 1.7%（sys / total），说明上下文切换与 syscall 开销可控 |
| 内存 | 峰值 RSS 36.55 MB，其中流水线 held 峰值 2.50 MB（受 cap 与预算双重约束） |
| 调度尾延迟 | 定时唤醒超出 max 2.599 ms（A 组 2146.224 ms） |
| 稳定性 | 全程无 panic、无任务异常、无锁中毒、无 `JoinError`，进程退出码 0 |

## 10. 正确性验证

| 验证项 | 方法 | 结果 |
|---|---|---|
| 处理结果确定性 | 同一 seed 下 Naive 与 Isolated 的 `p1_checksum` 比对 | 相同（15501350286454898337） |
| 执行位置不影响业务 | CLI 与 Desktop 的 11 项业务计数比对 | 全部一致 |
| 无数据丢失 | `p1_produced == p1_consumed == 请求数` | 200 == 200 == 200（P1） |
| 无资源泄漏 | `pool_pending/running == 0`、`held_end_bytes == 0` | 全部为 0 |
| 进度单调性 | `progress_non_monotonic` 计数 | 0 |
| 进度送达完整性 | 上报数 vs 前端实际收到数 | 16/16、22/22、20/20 |
| 取消语义完备性 | 四类取消（Token/Abort/Timeout/池作业）计数与预期比对 | 8/4/4/2，与设计一致 |
| 队列限流 | `cpu_queue_cap=32`、`channel_cap=8` 下的拒绝计数 | `pool_rejected=0`，`try_send` 背压 287 次 |
| 单元级行为 | `cargo test --release` | 14 passed；0 failed |
| 静态质量 | `cargo fmt --all --check`、`cargo clippy --release --all-targets -- -D warnings` | 均无输出（通过） |

## 11. 资源消耗

| 阶段 | 内存 held 峰值 | 说明 |
|---|---|---|
| P1 流水线 | 2.50 MB | 由 `channel_cap × batch_bytes` 上限决定 |
| P2 流水线 | 1.25 MB | 由内存预算护栏决定（预算 1.25 MB 未被突破） |
| 进程整体 | 36.55 MB RSS（B 组）/ 33.06 MB（A 组） | 含 Tokio 4 worker + 池 4 worker + blocking 线程池 |

线程构成（B 组）：Tokio 核心 worker 4 + `cpu-worker-*` 4 + `spawn_blocking` 按需线程 ≤ 512（本轮实际并发 5）。A 组无 `cpu-worker-*`，故 RSS 低约 3.5 MB，与额外 4 个线程栈量级吻合。

CPU 时间：A 组 10766 ms（user 10632.9 + sys 133.2）完成 10 个 CPU 作业；B 组 8808.1 ms 完成 8 个作业 + 取消 2 个，单位作业 CPU 开销基本一致，未见隔离带来的额外开销（差异来自作业数）。

## 12. 已知限制

| 编号 | 限制 | 影响 | 处置建议 |
|---|---|---|---|
| L1 | **队列中 CPU 作业的取消需等待槽位释放**。B 组 2 个仍排队的作业，取消标志即时生效但 `wait()` 观测到 max 677 ms 才确认，因为工作线程被前序长作业占满，无法及时出队丢弃 | 影响“取消后立刻释放内存/进度反馈”的产品体验（尤其大文件解析排队场景） | 在产品实现中增加：(a) 入队即插入可主动出队的句柄（`queue.remove_if`），或 (b) 作业内取消检查粒度（当前 4096 次迭代）收紧，或 (c) 限制队列深度并优先拒绝而非排队 |
| L2 | spawn-to-poll 延迟对饥饿不敏感（A 组 p95 仅 0.007 ms），因同 worker LIFO slot 立即执行新任务 | 若沿用该指标会误判“无饥饿” | 已将 timer overshoot 定为主指标；后续 PoC 复用此结论 |
| L3 | 内存预算基于自维护的 `held` 记账，不是进程实际 RSS 上限；分配器不归还内存时 RSS 可能高于记账值 | 预算护栏不能替代真正的内存保护 | 产品侧结合 `recent 分配采样`/`Glibc malloc_usable` 或自定义 `GlobalAllocator` 计量 |
| L4 | 单次运行、单台机器（Apple M1，8 逻辑核）；`overshoot_starved` 仅 1 个样本触发 | 统计功效有限，p99/max 对偶发抖动敏感 | 已做第 2 次复验（§5.1，结论一致）；后续在 CI 上跑 ≥ 5 次取中位，并在 x86_64 与 Linux 上复现 |
| L5 | 阻塞 I/O 走 `spawn_blocking` 的 blocking 线程池，未做该池的容量与超时治理验证 | 极端阻塞风暴下 blocking 线程数可能失控 | 归入 POC-02/POC-07 一并验证 |
| L6 | `--quick` 模式与 `standard` 模式共享同一程序，参数不同，正式结论只引用 `standard` | — | 报告与 ADR 均以标准模式数据为准 |
| L7 | 未验证“恢复”（中断后从 checkpoint 继续），§4.1 提到的任务恢复仅覆盖到“取消”侧 | 本轮不能证明恢复语义 | 排入 POC-06/POC-08 范围 |

## 13. 风险分析

| 编号 | 风险 | 可能性 | 影响 | 证据 | 缓解 |
|---|---|---|---|---|---|
| R1 | 若不隔离 CPU 密集解析，异步侧出现秒级停顿，Desktop 进度冻结、超时误判 | 高（已实测发生） | 高 | A 组 overshoot max 2146 ms、取消响应 p50 2164 ms | 采用独立 CPU Worker Pool（已由本 PoC 证实有效） |
| R2 | 专用线程池取消排队作业响应慢（L1） | 中 | 中 | B 组 cancel max 677 ms | 队列支持主动出队 / 收紧队列深度 |
| R3 | 单 CPU Pool 在多任务类型（JFR/HPROF/Profile）间争抢，出现队头阻塞 | 中 | 中 | 本轮 CPU 入队等待 p95 已达 2178 ms | 按任务类别拆分池或优先级队列；在 POC-07/POC-08 压测 |
| R4 | 内存预算记账与实际 RSS 脱钩（L3） | 中 | 高（可能 OOM） | P2 held 峰值恰等于预算，RSS 由 OS 决定 | 引入自定义分配器计量层 |
| R5 | `spawn_blocking` 池不受本 PoC 治理 | 低 | 中 | L5 | 后续 PoC 覆盖 |
| R6 | Workspace 拆分过细导致编译期耦合与循环依赖 | 低 | 中 | 当前单 member，尚未显现 | 按 JPA-09-003 目录与模块边界约束 |
| R7 | 结论对机器规格敏感（M1 8 核 vs 4 核低配） | 中 | 中 | L4 | 增加多规格复测门禁后再固化产品参数 |

上述 R1/R2/R3/R4 建议同步登记到 `docs/reports/JPA-P0-技术风险登记表.md` 的执行模型条目（沿用该表编号规则）。

## 14. 备选方案

JPA-09-004 §4.7 给出三条失败处理路线，本 PoC 对它们的评估：

| 方案 | 描述 | 优点 | 缺点 | 本 PoC 判定 |
|---|---|---|---|---|
| **S1 单一 Tokio Runtime + `spawn_blocking` 承担 CPU** | CPU 任务全部丢 `spawn_blocking` | 零自建组件 | blocking 池语义面向“阻塞 I/O”，容量与优先级不受控，CPU 任务与 I/O 任务混池互相挤压 | 不采纳为主方案 |
| **S2 Tokio Runtime + 自建专用 CPU Pool**（本 PoC 实验组） | 独立 OS 线程池 + Condvar 有界队列 + 作业取消标志 | 隔离彻底（实测 overshoot 2.6 ms）、队列可控可测、取消可传导、仅 2 个外部依赖 | 需自行实现取消排队（L1）；线程数需显式治理 | **采纳** |
| **S3 多 Tokio Runtime**（异步/计算各一个 runtime） | 计算侧单独 runtime，`Handle::spawn` | 复用 Tokio 任务体系（取消、await 友好） | 两个 runtime 的 worker 仍共享 CPU 配额，需要手工绑核；观测复杂度上升；未在本轮实测 | 备选，待 POC-07/08 压测对比 |
| **S4 独立 Worker Process** | CPU 分析放到子进程 | 内存崩溃隔离、可独立限流 | 进程间数据传输成本高（大 HPROF 对象图），Desktop 生命周期管理复杂 | 保留给 Agent Skill / 大规模场景，不作为 MVP 主路径 |
| S5 `rayon` 数据并行 | 用 rayon 线程池跑 split-merge | 实现简单 | 引入额外依赖，且取消语义（`should_stop`）粒度粗；队列背压不可控 | 未采纳（PoC 阶段倾向零额外依赖以观察底层行为） |

> 注：§4.7 明确“最终方案必须通过压力测试决定，不预先假设单一执行模型适用于所有任务”。本 PoC 只证明 S2 在混合负载下成立，不排除后续对特定任务族引入 S3/S4。

## 15. 结论

§4.6 五条通过条件逐项判定（程序输出，`poc/reports/data/POC-01-summary.txt`）：

| # | 通过条件 | 判定 | 依据 |
|---|---|---|---|
| 1 | CPU 密集型任务不会持续阻塞 Tokio 核心 Worker | **PASS** | 隔离组 overshoot p50/p99/max = 1.42/2.57/2.60 ms，超阈值样本 0；对照组 1.51/924.92/2146.22 ms，超阈值样本 1；改善 > 3× 门槛且 max 严格更低 |
| 2 | 有界 Channel 能够形成有效背压 | **PASS** | P1 背压 287 次，生产/消费 200/200（请求 200），held 峰值 2.50 MB，收尾 0 B |
| 3 | 任务取消不会造成资源泄漏 | **PASS** | 池 pending/running = 0/0，长任务收敛 4/8/4/4，`task_failures=0`，held 残留 0 B；取消响应 max 677 ms 记录为限制 L1 |
| 4 | 内存预算超限时能够安全停止或降级 | **PASS** | P2 拦截 1 次，生产/消费 5/5（请求 200），峰值 1.25 MB = 预算上限，未越界 |
| 5 | Desktop 与 CLI 可以调用同一 Application Service | **PASS** | 11 项业务计数一致，校验和相同；CLI 3 行 vs Desktop 20 事件为展示层差异 |

按 §22.2 结论分类，判定为 **PASS**：五条通过条件全部满足，且无任务异常、无业务计数不一致（§4.6 未将 L1 取消延迟列为否决条件，作为已知限制跟踪而非降级为 PASS_WITH_LIMITATIONS）。

**假设验证结论**：§4.2 四条技术假设全部成立；执行模型选型可进入正式架构决策。

## 16. 架构决策建议

1. **采纳 §4.3/§4.6 验证过的执行模型作为 JPA 核心执行架构基线**：
   - 异步协调：Tokio 多线程 runtime（`worker_threads` 由机器核数推导，MVP 默认 `min(4, cores)` 起步并允许配置）
   - CPU 密集分析：独立 CPU Worker Pool（专用 OS 线程 + Condvar 有界队列 + 作业级取消标志），**禁止**在 Tokio worker 上直接执行解析/聚合等 CPU 循环
   - 阻塞 I/O：`tokio::task::spawn_blocking`，与核心 worker 隔离
   - 流控：有界 Channel（容量按批次字节数与预算反推）+ `try_send` 背压
   - 内存：以 held 字节记账实现预算护栏，超限即停止投递（安全降级）而非中断已受理批次
   - 取消：协作式 `CancellationToken`（先注册 waiter 再查标志，避免丢唤醒）+ `AbortHandle` + 超时三层组合
   - 前端共用：Application Service 通过 `ProgressSink` trait 注入，Desktop 走事件通道、CLI 走节流打印，业务逻辑零分叉
2. **正式架构决策已落 ADR**：`docs/adr/JPA-ADR-001-执行模型.md`，状态 **ACCEPTED**（本 PoC 为 PASS，无需退回 PROPOSED）。
3. **必须在后续 PoC 中回补的验证点**：
   - POC-07 / POC-08：CPU Pool 在多任务族（JFR、HPROF、Profile）下的队头阻塞与优先级策略（对应 R3）
   - POC-06：真实解析负载下的内存预算与实际 RSS 关系，评估自定义 `GlobalAllocator` 计量（对应 R4/L3）
   - 后续：`spawn_blocking` 线程池容量治理（对应 L5）；任务“恢复”语义（对应 L7）
4. **需要产品侧修正的实现细节**：队列中作业的取消路径（对应 L1/R2），在正式实现中以“可主动出队的队列句柄”替代“等待出队确认”。
5. **门禁复用**：后续 PoC 一律沿用本报告的证据落盘约定（`poc/reports/data/POC-XX-*.txt`）与 `env_fingerprint()`，§22.3 七类证据齐备后方可出具结论。

---

## 附录 A：§22.3 证据要求对照

| §22.3 要求 | 本报告的证据 |
|---|---|
| 原始实验数据 | `poc/reports/data/POC-01-{naive-runtime,isolated-pool,minimal-cli,minimal-desktop}.txt`（含全样本序列） |
| 测试日志 | `poc/reports/data/POC-01-console.txt`（完整 stdout，EXIT=0）；`POC-01-recheck-2234.txt`（复验）；`cargo test --release` 14 passed |
| Benchmark 结果 | 本报告 §8、§9（含 p50/p95/p99/max 分位数与 CPU/RSS 计量） |
| 测试样本 | §5 实验数据表（100×128 KB 异步、5×1 MB 阻塞、200×256 KB 批次、625M 迭代/作业）；样本由固定 LCG 种子确定性生成 |
| 环境指纹 | `POC-01-summary.txt` 头部 + 本报告 §4 |
| 执行脚本 | §6.3 命令块（`cargo run --release -p poc-01-execution-model`） |
| 关键代码版本 | git `729885f`；`poc/poc-01-execution-model/src/` 五个源文件（共 2501 行）+ `Cargo.toml` + `poc/Cargo.lock` |
