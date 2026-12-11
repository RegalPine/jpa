# JPA-ADR-001：执行模型（异步 / CPU 密集 / 阻塞 I/O 的隔离方式）

- **状态**：ACCEPTED
- **日期**：2026-11-28
- **决策者**：架构（首轮 PoC 执行人），待用户复核
- **依据 PoC**：POC-01（结论 PASS），报告 `poc/reports/POC-01-实验报告.md`，原始证据 `poc/reports/data/POC-01-*.txt`
- **关联**：JPA-09-004 §4、§23.1；JPA-09-003（模块与单仓结构）；JPA-ADR-000（MVP 口径裁定）
- **要素完整性**：按 JPA-09-004 §23.1 九要素记录（背景 / 待解决问题 / 可选方案 / 实验结果 / 最终选择 / 选择理由 / 负面影响 / 替代路径 / 决策状态）

## 1. 决策背景

JPA 需要在同一进程内同时运行三类性质完全不同的工作：

1. **异步 I/O**：读取 JFR / GC Log / Thread Dump / HPROF 等采集产物，向 Desktop 前端推送进度事件。
2. **CPU 密集分析**：二进制流解析、事件解码与聚合、对象图构建、火焰图折叠、统计计算。
3. **阻塞 I/O**：JVM 进程探测、`jcmd`/`jstat`/`jmap` 等外部命令调用、SQLite 写入。

JPA-09-004 §4.2 提出「Tokio 适合异步任务协调」「CPU 密集型工作可以通过独立 Worker Pool 隔离」两条技术假设，§4.6 要求以「CPU 密集型任务不会持续阻塞 Tokio 核心 Worker」作为门禁。该决策直接决定 Core Engine 的线程模型、任务调度层、取消与内存治理机制，且一旦进入正式实现将被所有解析器与分析器复用，属于影响核心架构的决策，必须留 ADR。

## 2. 待解决问题

| 编号 | 问题 | 判定口径 |
|---|---|---|
| Q1 | CPU 密集任务是否会拖垮异步侧的调度时效（进度冻结、超时误判、UI 卡顿） | 定时唤醒超出量 p99 / max 与超阈值样本数 |
| Q2 | CPU 密集工作应采用何种隔离手段 | 单一 runtime vs 专用池 vs 多 runtime vs 子进程 |
| Q3 | 大规模分批数据如何在有限内存下流动 | 有界 Channel 是否产生有效背压；预算超限时能否安全停止 |
| Q4 | 取消语义如何贯穿三类任务且不留资源 | Token / Abort / Timeout / 池作业取消的收敛性与残留 |
| Q5 | Desktop 与 CLI 能否共用同一业务服务而不产生逻辑分叉 | 业务计数与校验和一致性 |
| Q6 | 阻塞 I/O 与 CPU 任务是否需要分离线程池 | `spawn_blocking` 隔离有效性 |

## 3. 可选方案

| 方案 | 描述 | 优点 | 缺点 |
|---|---|---|---|
| S1 | 单一 Tokio Runtime，CPU 密集任务也走 `spawn_blocking` | 零自建组件，实现最快 | blocking 池设计目标是「偶尔阻塞」，容量/优先级不受控；CPU 任务与外部命令争池；Q6 无法分离治理 |
| **S2** | Tokio Runtime（异步协调）+ **自建专用 CPU Worker Pool**（OS 线程 + Condvar 有界队列 + 作业级取消标志）+ `spawn_blocking`（阻塞 I/O） | 三类工作彻底分离；队列深度、拒绝、取消、入队等待全部可测；不引入额外第三方依赖 | 需自行实现线程池与取消排队；线程数需显式治理 |
| S3 | 多 Tokio Runtime（io runtime + compute runtime 各一套 worker） | 复用 Tokio 任务体系，await 语义一致 | 两个 runtime 仍共享物理 CPU 配额，需手工绑核/调 worker 数；观测与生命周期复杂度上升；本轮未实测 |
| S4 | CPU 分析放入独立 Worker Process | 崩溃与内存隔离最强，可独立限流与 kill | 大 HPROF 对象图的 IPC 传输成本高；Desktop 需管理子进程生命周期；调试复杂 |
| S5 | `rayon` 数据并行承担 CPU 侧 | 实现简单、split-merge 成熟 | 取消粒度粗（`should_stop` 轮询）；队列背压与拒绝策略不可控；新增依赖 |

## 4. 实验结果

POC-01 以标准混合负载（100 异步 I/O + 10 CPU 密集 + 5 阻塞 I/O + 200×256 KB 分批 + 20 随机取消/超时；Tokio `worker_threads=4`，CPU Pool `threads=4`，`channel_cap=8`，内存预算 1.25 MB）对照 S1 风格（对照组 A：CPU 直接跑在 Tokio）与 S2（实验组 B：CPU 跑在独立池）：

| 指标 | A：CPU 在 Tokio 内 | B：CPU 在独立池 | 判定意义 |
|---|---|---|---|
| 定时唤醒超出 p99 | 924.92 ms | **2.57 ms** | Q1 隔离后改善 ≈360× |
| 定时唤醒超出 max | 2146.22 ms | **2.60 ms** | A 组出现秒级 worker 占死 |
| 超阈值(>100 ms)样本 | 1 | **0** | A 组不满足 §4.6 第 1 条 |
| 取消响应 p50 | 2164.10 ms | **2.70 ms** | Q4 |
| 总时长 | 3796 ms | **2291 ms** | 隔离同时提升吞吐 |
| 平均占用核数 | 2.84 | 3.85 | B 组更充分利用 CPU |
| 峰值 RSS | 33.06 MB | 36.55 MB | 4 个额外线程栈，代价可接受 |
| P1 背压次数 / 生产=消费 | 289 / 200=200 | 287 / 200=200 | Q3 有界队列有效，无丢数 |
| P2 预算拦截 / held 峰值 | 1 / 1.25 MB | 1 / 1.25 MB | Q3 超限安全停止，未越预算 |
| 池收尾 pending/running | — | 0 / 0 | Q4 无泄漏 |
| CLI 与 Desktop 业务计数 | — | 11 项全等，校验和相同 | Q5 共用服务成立 |
| 任务异常 / 进度非单调 | 0 / 0 | 0 / 0 | 稳定性 |

§4.6 五条通过条件全部 **PASS**；`cargo test --release` 14 passed，`cargo fmt --check` 与 `cargo clippy -D warnings` 干净。

## 5. 最终选择

**采用 S2**，作为 JPA Core Engine 的执行模型基线：

1. **异步协调层**：Tokio 多线程 runtime。`worker_threads` 由机器核数推导（MVP 基线 `min(4, logical_cpus)`，可配置），仅承载 `tokio::fs` I/O、定时器、前端事件推送与任务编排，**禁止**在其 worker 线程上执行解析/聚合类 CPU 循环。
2. **CPU 密集层**：独立 CPU Worker Pool（专用 OS 线程 + `Mutex<VecDeque> + Condvar` 有界队列 + 作业级 `AtomicBool` 取消标志 + 队列满即拒绝）。线程数默认 = 物理核心数，可配置。
3. **阻塞 I/O 层**：`tokio::task::spawn_blocking`，与上述两层分离，专用于外部命令调用与非异步库。
4. **流控**：所有分批数据经**有界** Channel（`mpsc::channel(cap)`）+ `try_send` 背压计数；容量按 `batch_bytes × cap ≤ 预算份额` 反推，不得默认无界。
5. **内存治理**：以 held 字节记账实现预算护栏；`held + batch > budget` 时**停止投递**（安全降级），已受理批次正常完成，不中断在途任务。
6. **取消**：三层组合 —— 协作式 `CancellationToken`（`AtomicBool + Notify`，**先注册 waiter 再检查标志**以避免丢唤醒）、`task::AbortHandle`（注意 `JoinHandle` 不实现 `Clone`，需克隆 `abort_handle()`）、`tokio::time::timeout`；CPU 作业在计算循环内按固定粒度（基线 4096 次迭代）检查取消。
7. **进度与前端**：Application Service 通过 `ProgressSink` trait 注入前端；Desktop 走事件通道逐条推送，CLI 走每秒节流打印；**业务逻辑零分叉**，进度计数必须单调。
8. **工程组织**：Cargo Workspace 分 crate，PoC 与正式产品 crate 隔离（`poc/` 临时工程不产出正式 crate）。

## 6. 选择理由

1. **实测证据强于默认方案**：S1 在同一负载下出现 2146 ms 的定时唤醒延迟与 2164 ms 的取消响应，直接违反 §4.6 第 1/3 条；S2 将同一指标压到 2.6 ms，改善约两个数量级，且总时长反而下降 39.7%——隔离不是代价而是收益。
2. **可观测性**：自建池使 `pending / running / completed / cancelled_in_queue / cancelled_running / rejected / queue_wait` 成为一等指标，后续 POC（07/08 压力与调度）与产品运行时诊断可直接复用这套度量，而 S1/S3 只能看到 runtime 内部黑盒。
3. **符合 JPA 的任务画像**：JPA 的分析任务是「少而重」（单个 HPROF 解析可达分钟级、GB 级），与 Tokio 的「多而轻」调度模型天然不匹配；协作式抢占（迭代粒度检查取消）比依赖 runtime 的 work-stealing 更可控。
4. **零额外依赖**：CPU Pool 仅用 `Mutex + VecDeque + Condvar`，便于审计与移植（macOS/Linux/Windows 一致），不引入 `rayon`/`async-std` 等与后续内存计量方案冲突的抽象。
5. **满足 §4.3 第 9 项门禁**：`ProgressSink` 抽象已被证明能让 CLI 与 Desktop 共用同一 service 且业务计数完全一致，直接支撑 JPA-09-001 的三形态（Desktop / CLI / Agent Skill）复用要求。
6. **§4.7 允许并要求压测决定**：本决策由压测结果产生，不预先假设单一执行模型适用于所有任务——因此保留 S3/S4 作为特定任务族的替代路径。

## 7. 负面影响

| 编号 | 负面影响 | 严重度 | 缓解 |
|---|---|---|---|
| N1 | **队列中 CPU 作业取消响应慢**：POC 实测 max 677 ms，因工作线程被前序长作业占满，取消标志无法即时通过出队确认 | 中 | 正式实现改为「可主动出队」的队列句柄（取消时立即从 `VecDeque` 移除并计 `cancelled_in_queue`），或收紧 `cpu_queue_cap` 优先拒绝而非排队 |
| N2 | 线程数需人工治理：CPU Pool 线程 + Tokio worker + blocking 池叠加，在低核机器（2~4 核）上过订阅风险 | 中 | 以物理核数为唯一预算源，统一由 `ExecutionConfig` 计算并允许 `--max-threads` 覆盖；在 POC-07 压测低配 |
| N3 | 内存预算基于自维护 held 记账，**不等于进程实际 RSS 上限**；分配器不归还时 RSS 可能高于记账值 | 中 | 后续引入自定义 `GlobalAllocator` 做真实分配计量（POC-06 范围）；预算护栏与 OS 级内存告警双层 |
| N4 | 自建线程池承担正确性责任（锁中毒、丢唤醒、关停死锁），历史上 POC 阶段已出现一次屏障死锁设计缺陷 | 低-中 | 保留 `cpu_pool.rs` 的三个单元测试（执行/取消/满队拒绝）作为回归门禁；后续加 shutdown 并发压测 |
| N5 | 额外 4 个常驻线程带来约 3.5 MB RSS 与上下文切换开销 | 低 | 池按需扩缩或空闲线程超时退出，产品阶段权衡 |
| N6 | 结论基于单台 Apple M1 / 8 逻辑核 / 单次运行，`overshoot_starved` 仅 1 个样本触发 | 中 | CI 上跑 ≥5 次取中位，并在 x86_64 / Linux 复现后再固化默认参数 |
| N7 | 有界队列 + 拒绝策略会把背压传导到上层，调用方必须处理 `submit()` 返回 `None`，API 复杂度上升 | 低 | 在 Core Engine 层统一封装为 `SubmitError::QueueFull`，禁止 `unwrap` |

## 8. 替代路径

若后续 PoC 或产品实测推翻当前选择，按下述顺序演进（均以本 ADR 为 SUPERSEDED 目标）：

1. **→ S3（多 Tokio Runtime）**：若在真实 JFR/HPROF 负载下发现自建池的取消/调度语义不足以表达任务依赖（需要任务间 `await` 组合），则将 CPU 侧改为独立 compute runtime，保持三层分离的度量接口不变。触发条件：CPU 任务需要深度 await 组合的比例 > 30%。
2. **→ S4（独立 Worker Process）**：若单进程内存天花板成为 HPROF 大对象图的硬约束，或需要「崩溃不影响 UI 进程」的产品级隔离，则将 CPU Pool 提升为子进程，通过共享内存/流式协议传递中间结果。触发条件：POC-05/POC-06 出现无法通过预算护栏控制的 RSS 超限。
3. **→ S5（rayon 或类似数据并行）**：仅当出现规则的可并行分段（如事件流分片聚合）且实测收益 > 2× 时，作为 CPU Pool 内部的一种 job 实现引入，不改变对外层与队列语义。
4. **局部回退 S1**：对确认「轻量且短」的 CPU 工作（如单行正则统计），允许直接在 Tokio 上同步执行，但必须由 POC-07/08 给出耗时上限（基线：单任务 < 10 ms 且占提交量 < 5%）。

任何替代路径的启用都必须重新出具 PoC 报告（JPA-09-004 §22）并将本 ADR 置为 SUPERSEDED，不得在不留记录的情况下混用执行模型。

## 9. 决策状态

**ACCEPTED**（2026-11-28）

- 依据：POC-01 结论 PASS，§4.6 五条通过条件全部满足（判定明细见 `poc/reports/data/POC-01-summary.txt`）。
- 状态生效范围：Core Engine 执行模型、任务调度层、取消与内存治理机制、Desktop/CLI 共用服务边界。
- 待复核事项：N1 的队列主动出队改造、N6 的多机器复现，两项完成后本决策的最终参数（线程数/队列容量/预算比例）才进入 1.0.0 冻结；在此之前不得引用本 ADR 的数值作为产品并发能力承诺（§4.4 明确该数字为 PoC 初始实验参数）。
