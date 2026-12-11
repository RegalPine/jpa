# POC-11 实验报告：GC 与线程分析验证（§14.1 九项 / §14.2 八项 / §14.3 虚拟线程 / §14.4 五条件）

> 依据 `JPA-09-004《技术验证与 PoC 计划》.md` §14 执行，报告结构遵循 §22.1，结论分类遵循 §22.2，证据要求对应 §22.3。
> 数据采集与结论分别是两个可复现动作：
>
> ```bash
> bash poc/poc-11-analysis/java/collect.sh --quick        # 真实 JVM 采集 → fixtures/
> ./poc/target/release/poc-11-analysis run \
>   --console poc/reports/data/POC-11-console.txt \
>   --json    poc/reports/data/POC-11-analysis.json       # 解析与分析 → 同源两份证据
> ```
>
> 本轮最有价值的产出不是「九项都算出来了」，而是**四个语义陷阱被真实样本抓到并改掉**：
> ZGC 的 STW 藏在相位行里（按 kind 过滤会整批漏掉）、ZGC 的收集器名会被
> `[gc,init] Using legacy single-generation mode` 顶掉、`ownable synchronizers`
> 只有 `jstack -l` 才输出（`jcmd Thread.print` 一条都没有，**归因已于 P3 Stage B-5
> 限定为 `-l` 标志，见 §10.4 更正段**）、
> `RUNNABLE` 的 socket-read 线程 CPU 占比 0.000。

## 1. 基本信息

| 项目 | 内容 |
|---|---|
| PoC ID | POC-11 |
| 实验名称 | GC 与线程分析验证 |
| 规范依据 | JPA-09-004 §14（§14.1 GC 九项 / §14.2 线程八项 / §14.3 虚拟线程 / §14.4 五条通过条件）；判定用语 JPA-09-001 §16.5 |
| 执行版本 | git HEAD（工作区含未提交的 poc-08/poc-11 改动）；`poc/poc-11-analysis` release 构建 |
| 采集环境 | Temurin **OpenJDK 21.0.13.1+2-LTS**（arm64）+ Oracle **JDK 1.8.0_202**（x86_64，走 Rosetta）；Apple M1 / 8 核 / macOS |
| GC 样本 | **10 份真实日志**：G1（churn / promote / mixed / full / humongous）、Serial、Parallel（churn / promote）、**ZGC**、**JDK 8 传统格式**；行数区间 349 ~ 45 043 |
| 线程样本 | **11 份 dump**：`deadlock` / `threeway`（3 元环）/ `notdeadlock`（有序取锁反例）/ `selflock`（重入反例）/ `monitor`（混合锁形态）/ `io`（RUNNABLE 但不吃 CPU）/ `lifecycle`（同一进程两次快照）/ `deadlock-l`、`monitor-l`（`jstack -l` 对照）/ 既有基线 GD-003；另加 `virtual.json` |
| 测试规模 | `cargo test -p poc-11-analysis`：**42 单元全绿**（含 8 条跑真实 fixture 的断言）；`cargo fmt --check` 与 `cargo clippy --all-targets -- -D warnings` clean |
| 工程位置 | `poc/poc-11-analysis/`：`lib / gclog / gcanalysis / threaddump / waitgraph / vthread / report / main` 8 模块 + `java/{GcWorkload,Deadlock,VThread}.java` + `java/collect.sh` |
| 结论 | **PASS**（§14.4 五条全 PASS；限制见 §12） |

## 2. 技术假设

| 编号 | 技术假设 | 验证方式 | 结果 |
|---|---|---|---|
| A1 | 一份解析器能覆盖 JDK 9+ 统一格式与 JDK 8 传统格式 | 两类真样本各跑一遍，逐字段核对 | **成立**：统一格式 9 份 + Legacy 1 份自动识别（`Legacy`/`Unified`），JDK 8 的 `[GC (Allocation Failure) [DefNew: 26195K->397K(29504K), 0.0029173 secs] 26195K->397K(95040K), 0.0031939 secs]` 解析出 1776 个周期 |
| A2 | GC 事件可由 `GC(n)` 跨行聚合成完整周期 | 统计「拿到汇总行」的比例与不完整周期数 | **成立**：10 份样本 `不完整 = 0`（并发周期行按无堆链形态单独识别） |
| A3 | 停顿时长 = 汇总行的毫秒 | 与 ZGC 对比 | **不成立（本轮推翻）**：ZGC 汇总行**没有毫秒**，STW 只在 `gc,phases` 的 `Pause Mark Start 0.010ms` 里；且一周期有多段需求和（0.010+0.005=0.015） |
| A4 | 收集器名可从 `Using …` 行取 | 与 ZGC 日志对比 | **不成立（本轮推翻）**：ZGC 第 3 行是 `[gc,init] Using legacy single-generation mode`，被当成收集器名（实测输出 `collector=Some("legacy single-generation mode")`）。限定为 `[gc] Using …` 后得到正确值 `The Z Garbage Collector` |
| A5 | 线程 dump 一次采集即可覆盖 §14.2 八项 | 逐项核对 | **不成立（本轮推翻）**：`jcmd Thread.print` **完全不输出** `Locked ownable synchronizers`（实测 5 份 dump 全 0），必须用 `jstack -l`（同进程 13 / 16 条）。能力取决于**采集命令**而不是 JVM |
| A6 | `RUNNABLE` 可推出线程在消耗 CPU | 用 socket I/O 造样本 | **不成立（本轮推翻并作为硬约束）**：`io-read` 线程状态 RUNNABLE、栈停在 `sun.nio.ch.SocketDispatcher.read0`，`cpu=0.66ms / elapsed=1350ms = 0.000` ⇒ 状态层永不推断 CPU |
| A7 | 死锁检测只需给出线程名 | 与 JVM 自身 `Found one Java-level deadlock` 段落对比 | **成立且加强**：3 个环（2 元×2、3 元×1）的逐跳 `thread→lock→owner` 均能定位到 dump 行号；11/11 份 dump 与 JVM 结论一致 |
| A8 | 堆增量可以近似分配速率 | 用负载程序自报计数交叉核对 | **成立（下界意义成立）**：GC 推算值 / 应用自报值 = **1.00 ~ 1.33×**（g1-promote 1.00×、g1-churn 1.07×、g1-hum 1.33×），同数量级可用，但仍只能自称下界 |
| A9 | 虚拟线程与载体线程可靠 tid 区分 | 实测 JSON dump | **不成立（本轮推翻）**：虚拟线程 tid 20/22/24/26 与载体 tid 21/23/25/27 **交叠分布**（4 例相邻）。分类只能按栈帧（`VirtualThread.run` / `runContinuation` / `parkOnCarrierThread`），零重叠由此得证 |

## 3. 实验目标

1. **§14.1 九项**在**四种收集器 + 两代日志格式**上逐项产出可回溯数字，并区分 Observed / Absent。
2. **§14.2 八项**在真实 dump 上建立等待图并给出死锁环证据，同时用三个反例（有序取锁 / 重入 / wait-notify）证明**不误报**。
3. **§14.3** 只做「身份不混淆」的最小验证（完整虚拟线程能力留 P6）。
4. **§14.4 五条**逐条判定，其中第 2、3、4 条以断言形式落进代码（不是文档承诺）。

**不作为本 PoC 目标**：GC 参数调优建议、堆转储分析（POC-09/12）、Trace 关联（POC-12）、请求延迟与 GC 的因果推断（本轮无请求侧数据）。

## 4. 实验环境

| 项目 | 实测值 |
|---|---|
| JDK 21 | Temurin OpenJDK 21.0.13.1+2-LTS（arm64），`javac` / `jcmd` / `jstack` 可用 |
| JDK 8 | Oracle JDK 1.8.0_202（x86_64，经 Rosetta），`-Xloggc` 传统格式可用；编译用 `-source 8 -target 8` |
| 负载 | `GcWorkload`（churn / promote / full / humongous）、`Deadlock`（**7 个 mode 分支 → 11 份快照**：deadlock / threeway / notdeadlock / selflock / monitor / io / lifecycle，其 lifecycle 采 3 份、deadlock 与 monitor 各带 `jstack -l` 对照件）、`VThread`（4 类虚拟线程 + 线程池对照）<br>**本行原写「6 种 mode」，与代码不符**：`Deadlock.java` 的 switch 是 7 个分支，文件头注释只列了 5 个（io / lifecycle 后加而未同步）。该错数会直接使 Stage 4 的「11 份 dump / 6 mode 对账」少校一类场景 ⇒ P6 入口文档 **PD-25**；逐份实测与逐跳行号见 `tests/golden/thread/POC-11-deadlock-modes-11-dumps.yaml` |
| 采集参数 | `-Xlog:gc*,gc+age=trace,gc+cpu=debug,safepoint:file=…:time,uptime,level,tags`；堆 `-Xmx96m ~ 256m`；时长 4 s（`--quick`） |
| 关键调参 | Mixed 周期需要 `-XX:InitiatingHeapOccupancyPercent=15 -XX:G1MixedGCCountTarget=1 -XX:G1HeapWastePercent=1` 才在 4 s 窗口内出现（默认 IHOP 45% 的短样本**测不出 Mixed**） |
| 依赖 | `serde` / `serde_json`，全程 `--offline` |
| 可复现性 | 负载程序固定分配模式；GC 日志由 `jcmd` 直写文件；dump 由 `jcmd/jstack` 对活进程抓取，脚本记录 pid、行数、字节数、sha256 前缀 |

## 5. 实验数据

`poc/poc-11-analysis/fixtures/meta.txt` 逐条记录「命令 + 参数 + 行数 + 字节 + sha256」，摘要：

| 样本 | 类型 | 规模 | 关键形态 |
|---|---|---|---|
| `gc/g1-churn.log` | Unified | 22 260 行 / 1302 周期 | 纯 Young，`G1 Evacuation Pause` 单一原因 |
| `gc/g1-promote.log` | Unified | 17 719 行 / 983 周期 | 高存活率，堆 23M→85M 不降 |
| `gc/g1-mixed.log` | Unified | 24 269 行 / 1319 周期 | **Mixed=59**、Concurrent=64、Young=1196 |
| `gc/g1-full.log` | Unified | 349 行 / 19 周期 | **Full=7**（`G1 Compaction Pause`）、Mixed=1、Concurrent=3 |
| `gc/g1-hum.log` | Unified | 45 043 行 / 3912 周期 | **`G1 Humongous Allocation`=1956**、`Pause Young (Concurrent Start)` |
| `gc/serial-churn.log` | Unified | 41 757 行 / 4168 周期 | `DefNew` / `Tenured` 分代明细，原因 `Allocation Failure` |
| `gc/parallel-churn.log` / `parallel-pro.log` | Unified | 27 482 / 13 605 行 | `PSYoungGen` / `ParOldGen`；**Parallel 独有原因 `Ergonomics`=411** |
| `gc/zgc-churn.log` | Unified | 18 466 行 / 430 周期 | `Garbage Collection (Allocation Stall)`、堆形态 `256M(100%)->46M(18%)`、**无分代明细** |
| `gc/jdk8-serial.log` | **Legacy** | 1796 行 / 1776 周期 | JDK 8 `-Xloggc`，单位 K，双时间戳 |
| `threaddump/deadlock.txt`、`threeway.txt` | jcmd Thread.print | 138 / 158 行 | JVM 自报 `Found one Java-level deadlock` + `Found 1 deadlock.` |
| `threaddump/notdeadlock.txt`、`selflock.txt`、`monitor.txt`、`io.txt`、`lifecycle-{1,2}.txt` | jcmd Thread.print | 102 ~ 178 行 | 反例与状态/生命周期证据 |
| `threaddump/deadlock-l.txt`、`monitor-l.txt` | **jstack -l** | 176 / 189 行 | ownable synchronizers 13 / 16 条 |
| `threaddump/virtual.json` | jcmd Thread.dump_to_file -format=json | 13 247 B | 4 虚拟线程 + 4 载体 + 11 平台线程，6 个 container |

## 6. 实验方法

1. **先采数据，再写解析器**：解析逻辑对着真实字节写，避免「按文档想象格式」。§2 的 A3/A4/A5/A9 四条错判全部来自真样本。
2. **正向样本 + 反例成对设计**：死锁必须配「有序取锁」「重入」「wait/notify」三个反例，否则任何「把所有等待当环」的实现都能通过。
3. **两个采集工具并采同一进程**（`jcmd Thread.print` 与 `jstack -l`），差异本身作为被测事实。
4. **应用侧独立计数**：`GcWorkload` 打印自身 `allocated_bytes` / `batches`，给 GC 日志推出的分配速率做对照，而不是让解析器自证。
5. **每条指标带 `Provenance(file, line, text)`**：§14.4 第 5 条要求「证据化表达」，实现方式是指标结构体就带出处字段，缺出处的项在 console 上显式打 `[无行级出处]`。

## 7. 实验参数

| 参数 | 值 | 说明 |
|---|---|---|
| 统一格式装饰段 | `time,uptime,level,tags` | 保留 uptime 供跨度计算 |
| `gc,age` 级别 | trace | 取 age-table 做晋升记账 |
| `gc,cpu` 级别 | debug | User/Sys/Real 与 pause 并列 |
| 堆大小 | 96 / 128 / 192 / 256 MB | 小堆才能在 4 s 内逼出 Full/Mixed |
| 采样时长 | 4 s（`--quick`）/ 10 s | Full GC 样本 `java_rc=1 oom=1` 属预期（内存压力所致，日志仍有效） |
| 快照间隔 | lifecycle 两次快照 1.0 s / 4.0 s | 短命线程存活 1.5~3.0 s，间隔必须覆盖其上界才拿得到差集 |
| 分配速率容差 | 比值 > 10× 或 < 0.1× 判「不可用」 | 与 3 个数量级误差的直觉阈值对齐 |

## 8. 实验结果

### 8.1 §14.1 GC 九项（10 份样本汇总）

| 项 | 结论 | 代表数字 |
|---|---|---|
| 1 周期识别 | PASS | 430（ZGC）~ 4168（Serial）个周期；`不完整=0` |
| 2 Pause 识别 | PASS | G1-churn 中位 **0.319 ms** 最大 1.046 ms；Mixed 样本最大 **8.857 ms**（一次 `Pause Young (Mixed)`）；ZGC 中位 **0.021 ms**；JDK 8 中位 0.291 ms |
| 3 Heap Before/After | PASS | G1-churn 回收中位 117 760 KiB；g1-mixed 出现 **5 个「不降反升」周期**（Full 前形态）；ZGC 回收中位 184 320 KiB |
| 4 GC Cause | PASS | G1：`G1 Evacuation Pause` / `G1 Humongous Allocation` / `G1 Compaction Pause`；Serial/Parallel：`Allocation Failure`；**Parallel 独有 `Ergonomics`=411**；ZGC：`Allocation Stall`=411 / `Allocation Rate`=16 / `Warmup`=3；g1-full 无原因 4 个（并发周期行无括号原因，如实上报） |
| 5 Collector | PASS | `G1` / `Serial` / `Parallel` / `The Z Garbage Collector`；Legacy 样本判 **ABSENT**（JDK 8 无 `Using` 行，须从 `CommandLine flags` 判读） |
| 6 Young/Mixed/Full | PASS | 跨样本出现 **Young / Mixed=59 / Full=7 / Concurrent / Cleanup / Other**，四类可区分 |
| 7 Allocation Rate | PASS（下界） | 35 180 ~ 37 349 MiB/s（churn 类）；与自报计数比 **1.00 ~ 1.33×** |
| 8 Promotion Rate | PASS（分代收集器） | G1 系样本老年代净增≈0（回收及时），age-table 记账 1.65 GiB（g1-mixed）；**ZGC / Serial-churn 报 ABSENT**，不凭空造 0 |
| 9 GC Overhead | PASS | G1-churn 11.412%；Serial 7.656%；Parallel-churn 8.330%；Parallel-promote **56.087%**；ZGC **0.255%**；JDK 8 13.765%；g1-full 87.129%（14 ms 跨度的样本内，短窗口不可外推） |

### 8.2 §14.2 线程八项（11 份 dump 合并）

| 项 | 结论 |
|---|---|
| 线程身份 | 240 个条目，163 个 Java 线程身份字段（`#序号 + nid + prio`）齐备；**同一份 dump 内 nid 冲突 0 次**（跨 dump 的重复属不同进程，不计入） |
| 线程状态 | 5 类：`RUNNABLE`=89、`TIMED_WAITING`=49、`WAITING`=15、`BLOCKED`=10、`(非 Java 线程)`=77 |
| 线程生命周期 | lifecycle 两次快照 **27 → 21 线程**，差集命中 `short-lived-0/1/2`（共 6 个结束），`elapsed` 提供存活时长 |
| 线程等待 | monitor 竞争（`- waiting to lock`）10 处；等待通知（`waiting on` / `parking to wait for`）26 处，**两类分开计数** |
| Monitor | `- locked <addr>` 26 处（含对象地址与类型名） |
| Synchronizer | ownable 条目仅存在于 `jstack -l` 样本（13 / 16 条），`jcmd Thread.print` 为 0 |
| 锁拥有关系 | 等待图 10 条 `waiter→lock` 边，`lock→owner` 覆盖全部 `- locked` 对象 |
| 死锁候选 | 检出 3 个环（2 元 ×2、3 元 ×1），与 JVM 结论 **11/11 份一致** |

### 8.3 §14.3 虚拟线程

4 虚拟线程（busy / parked / pinned / parked-2）+ 4 载体（`ForkJoinPool-1-worker-1..4`）+ 11 平台线程；挂载 2、未挂载 2、**pinning 1**；三集合零重叠；`tid` 交叠 4 例。

> 本节是**原轮**结论。§14.3 明写留到 P6 的三项（Mount/Unmount 时序、Pinning 持续时长、虚拟线程×线程池组合语义）已在 **§17 P6 补章** 单独实跑与判定，原轮数字不改写。

## 9. 性能数据

本 PoC 的耗时数据（解析 10 份日志 + 11 份 dump 的总耗时 **< 1.5 s**，单次 `run` 端到端）不构成指标重点，因此不列并行/规模数字，避免与 POC-08 的规模结论混用。

| 指标 | 数值 | 说明 |
|---|---|---|
| 最大 GC 日志解析 | 45 043 行 / 6.3 MB → 3912 周期，无丢弃 | 单遍流式，常数内存（按 id 聚合的表随周期数增长，已记为限制） |
| dump 解析 | 189 行 → 44 线程条目 | — |
| 全量分析 | ~1.0 s | 与 `cargo test` 同数量级 |

## 10. 正确性验证

### 10.1 死锁环证据（§14.4 第 3 条）

```
◆ threeway.txt · 长度 3 · 来自 自研等待图
   dl-3a -等待 0x…82d0 -> 被 dl-3b 持有
   dl-3b -等待 0x…82e0 -> 被 dl-3c 持有
   dl-3c -等待 0x…82c0 -> 被 dl-3a 持有
   回到 dl-3a，构成 3 元环
   出处：threeway.txt:14
```

三条反例同样被断言锁死：`ordered_locking_is_not_a_cycle`（A 持 1 等 2、B 只持 2 ⇒ 有边无环）、`reentrant_self_wait_is_not_a_cycle`（owner == waiter 不算环）、`object_wait_does_not_enter_the_graph`（`Object.wait()` 不进图）。真实样本侧 `negative_fixtures_produce_no_cycles` 对 `notdeadlock` / `selflock` / `monitor` 三份断言「环为空 **且** JVM 也未声明」，两个方向同时为空才算一致。

### 10.2 RUNNABLE 语义（§14.4 第 2 条）

代码层把「状态能否推出 CPU 使用」写成一个**恒 false** 的函数 `JavaState::implies_cpu_running()`，并有测试遍历全部 7 个状态断言其为 false；判定改用 `cpu_implied()`：只有 `cpu / elapsed > 0.5` 才允许说「有 CPU 证据」。实测最强样本：

```
"io-read" #21 [27411] prio=5 os_prio=31 cpu=0.66ms elapsed=1.35s …
   java.lang.Thread.State: RUNNABLE
        at sun.nio.ch.SocketDispatcher.read0(java.base@21.0.13.1/Native Method)
```

状态是 RUNNABLE，比值 0.000 ⇒ 若按状态翻译就是错的。测试 `io_thread_runnable_has_no_cpu_evidence` 直接对该样本断言 `!implied && cpu_ratio < 0.01`。

### 10.3 虚拟线程身份（§14.4 第 4 条）

JSON 里**没有** `virtual: true` 字段（最初按直觉数 `"virtual"` 键，得到 0，属于「指标看似有值其实什么都没测」的典型）。身份只能从栈帧推：

- 虚拟线程：`java.lang.VirtualThread.run(VirtualThread.java:329)`
- 载体（挂载中）：`VirtualThread.runContinuation` / `jdk.internal.vm.Continuation.run`
- **pinning**：`VirtualThread.parkOnCarrierThread`（唯一命中的就是 `vt-pinned`）

tid 交叠（20↔21、22↔23、24↔25）被做成断言，防止将来有人为了「性能好算」改成按 tid 区间猜身份。平台线程池 `pool-worker` 被显式断言**不得**判为虚拟线程。

### 10.4 采集工具差异（本轮新增事实）

`jcmd <pid> Thread.print` 与 `jstack -l <pid>` 对同一进程的输出不同：**前者没有任何 `Locked ownable synchronizers` 段**（实测 5 份全 0，后者 13 / 16 条）。断言 `ownable_synchronizers_need_jstack_l_not_jcmd_print` 把这条钉住。对产品的直接影响：§14.2 第 6 项（Synchronizer）**必须**用 `jstack -l` 或 JFR 的锁事件，否则永远是 0 且无人察觉。

**更正（P3 Stage B-5，2026-12-01 四路单变量复测）**：本轮两组样本之间**同时**变了
工具与 `-l` 两个变量，因此「jcmd 不给 ownable」是过度归因。固定同一进程只改标志的
实测：`jcmd Thread.print` 0 处 / `jcmd Thread.print -l` **13 处**（含 1 条非 None）/
`jstack` 0 处 / `jstack -l` 13 处 ⇒ 决定 ownable 段有无的是 **`-l`**，与用 jcmd 还是
jstack 无关。本轮结论里仍然成立的部分：缺段必须读成 **ABSENT 而不是 0**（R-31），
采集命令仍是线程分析契约的一部分；需修正的部分：采集侧约采用 `jcmd Thread.print -l`
即可覆盖持锁链，不必强制双工具（双工具保留是为了独立通道互校）。同时本轮另外
发现：`MvpWorkload.expected.yaml` / `collect-scenarios.sh` 记录的「`jcmd Thread.print -l`
给 0 处」是首轮回填时沿用 `^Locked` 顶格锚定的**计数口径 bug**，已修正。

### 10.5 解析层的四处修正（都带回归断言）

| 缺陷 | 症状 | 修正 |
|---|---|---|
| 标签被逗号截断（`gc,start` → `gc`） | 所有 start 行被当汇总行：`cause` 变成 `"192M"`、`kind` 丢失 | 保留完整标签串；断言 12 条标题分类全对 |
| 堆链解析取整段前缀 | ZGC `Garbage Collection (Allocation Stall) 256M(100%)->46M(18%)` 解析成 None | 改为围绕 `->` 双向扫合法字符的 token 解析 |
| 汇总行无条件覆盖 pause | ZGC 汇总行无毫秒 ⇒ 相位里取到的 0.015 ms 被擦成 None | 仅当汇总行真有毫秒才覆盖；相位 `Pause *` 求和 |
| 头行引号位置假设 | `parse_header` 对 `"main" #1 …` 取 `l[1..0]` **直接 panic**（6 个测试同时炸） | 先 `strip_prefix('"')` 再找闭合引号 |

另有两处口径自纠：`uptime` 取值不能用 `split(": ").last()`（日期里也有冒号，导致 JDK 8 跨度恒为 0）；nid 唯一性只能在**同一份 dump 内**判（跨进程统计得到 167 次「重复」是伪指标）。

## 11. 资源消耗

| 项 | 实测 |
|---|---|
| 采集产生的样本体积 | 29 MB（10 份 GC 日志 + 11 份 dump + JSON + meta） |
| 单次运行内存 | 解析期常驻 < 60 MB（按 `GC(n)` 聚合的表随周期数线性增长，见 §12 第 4 条） |
| 采集耗时 | `--quick` 约 2 分钟（含 8 次 JVM 启动与 6 次 attach） |
| 分析耗时 | < 1.5 s |

## 12. 已知限制

1. **分配速率只能到下界**：GC 日志不含总分配字节，本实现用「相邻周期 after→before 的堆增量」累加，并用负载自报计数交叉核对（比值 1.00 ~ 1.33× 通过）。**换成真实应用时若无自报计数，此指标只能标为下界**，不得当分配量报表；要精确值得靠 JFR `jdk.ObjectAllocationInNewTLAB`（属 P4 采集链路）。
2. **短窗口内的 Overhead 不可外推**：`g1-full.log` 的 87.129% 是「14 ms 采样窗口」内的比值，不是应用整体 GC 占比。指标已把跨度来源（首末周期 uptime）写进 `extra`，但读报表的人仍容易误读。
3. **JDK 版本覆盖只有 21 与 8**：§14.1 要求「对不同 JDK 和 GC 算法分别建立测试数据」——GC **算法**覆盖 G1 / Serial / Parallel / ZGC 四种（含 Shenandoah 未测，本机 JDK 21 可再补），**版本**只有两档；JDK 11 / 17 本机不可得。
4. **解析器按周期聚合的表是内存驻留**：45 043 行样本聚出 3912 个周期对象无压力，但千万行级日志需要流式聚合（与 POC-08 的溢写结论一致，产品实现要沿用）。
5. **线程状态是单次快照**：除 lifecycle 用了两次快照相减，其余「等待时长 / 状态迁移」都无法从单份 dump 推出；`elapsed`、`cpu=` 是累计量，不是增量。
6. **§14.3 只验身份**：Mount/Unmount 的事件时序、Pinning 的持续时长、虚拟线程与线程池的组合语义都未验（留 P6）。→ **P6 Stage 0.3 已补验**，见 §17；补章另登记两条新限制（采样频率分辨不出挂载周期、`virtual` 标记在本机 JDK 21 不存在故标记臂只能走构造件）。
7. **无请求侧数据**：因此 §14.4 第 5 条只能验「不做越界断言」，不能验「GC 停顿与请求延迟的关联是否正确」——这一点在实现里被写成 `request_data_available: false` 常量，等真实 HTTP 指标接入后再改。
8. **死锁证据不含时间维**：dump 是瞬时状态，无法证明环持续了多久；「持续阻塞」需要多个时刻或 `jcmd Thread.print` 序列（lifecycle 模式已铺路）。

## 13. 风险分析

| ID | 风险 | 等级 | 处置 |
|---|---|---|---|
| R-23 | 用外部工具当唯一 oracle 导致同源自证 | 中 | 本轮用 **JVM 自报死锁段落**、**负载自报分配计数**、**两个采集工具对照**三类独立锚点；三者都能翻车（§10.4 就是采集工具自己能力不齐） |
| 新增 | **采集命令决定可观测面**（ownable 段只有带 `-l` 的采集有，见 §10.4 更正） | 高 | 采集侧至少一路带 `-l`（已落 collect.sh），解析侧对缺段报 **ABSENT 而非 0**；WP-P3-009 的实现必须显式声明用哪种命令 |
| 新增 | 词汇按 G1 假设编写（`Pause *`、`Using X`、堆链带毫秒） | 高 → 中 | 四收集器样本 + 断言锁住；ZGC 的三处差异全部有测试 |
| 新增 | 「指标为 0」与「样本不含该现象」混淆 | 中 | `Metric::absent` 与观测值分离，console 打 `[ABSENT]` 并附原因 |
| 新增 | 状态字段被下游当成 CPU 语义使用 | 高 | `implies_cpu_running()` 恒 false + 遍历断言 + `cpu_implied()` 走 cpu/elapsed 证据；结论进 ADR/DoD |
| 继承 | JDK 11/17 未覆盖 | 中 | 环境受限登记；11 与 17 的统一格式差异（如 `Pause Full (Metadata GC Threshold)`）待补 |
| 继承 | Shenandoah / 分代 ZGC 未采 | 低 | 本机可采但未列入本轮范围；记为 POC-11 后续补采 |
| P6 新增 | **快照样间隔不足以分辨挂载周期**（vp 夹具的 park/unpark 周期≈700 ms，快照间隔 2~5 s） | 高 | 挂载时序只能用**载体侧**的 MOUNTED→IDLE 迁移与新载体出现作证；虚拟线程侧的 unmount→mount 振荡不可分辨，已写进 §17.7 限制，WP-P6-002 不得拿本夹具声称能算出单次挂载时长 |
| P6 新增 | **挂载归属只能给载体侧计数**（单份 JSON 快照里虚拟线程栈无载体编号） | 高 | `vthread_timing::MOUNT_ATTRIBUTION` 常量钉住禁令，进 V2 证据行与 WP-P6-002 DoD；任何「某虚拟线程挂在某载体上」的输出都是编造 |
| P6 继承 | JDK 25 臂不可测（本机只 Temurin 21 arm64 + JDK 8 x86_64） | 中 | 不写「兼容新版 JDK」；`virtual` 标记路径只能在构造件上验（§17.4） |

## 14. 备选方案

| 方案 | 状态 | 说明 |
|---|---|---|
| 自研文本解析（本方案，两种格式） | **已验证，采纳** | 10 份真样本全部零丢弃；不依赖 JDK 在位 |
| 交给 `gceventparser` / JDK 自带工具转 JSON 再读 | 备选 | 引入外部依赖且 JDK 8 传统格式没有官方 JSON 出口；可作为交叉校验通道（沿用 ADR-005 D2 的 provenance 三态） |
| 用 JFR 事件替代 GC 日志做 Pause/分配 | 互补（推荐后续） | 分配速率的精确值只能从 JFR 拿；本轮已证明「堆增量法」是下界 |
| 死锁只信 JVM 段落 | **否决** | JVM 只在 `Thread.print` 时给出结论；本轮样本里只看到 monitor 环（`deadlock-l.txt` 的死锁段全为 `waiting to lock monitor`），当时据此写的「不覆盖 ownable synchronizer 的死锁」已被 GD-S07 推翻——`jcmd Thread.print -l` 确实会给 `waiting for ownable synchronizer … held by` 的第 2 个环。否决结论本身不变：自研等待图仍是必需能力（JVM 只在被要求时算一次、不跨快照、且缺 `-l` 时持锁清单为空），两者互为校验 |
| 按 tid 区间区分虚拟线程 | **否决** | §10.3 的交叠证据 |

## 15. 结论

**PASS**。§14.4 五条逐条成立：

1. **线程状态语义正确**：163 个 Java 线程全部落在六态内，77 个 VM/原生线程单独标注，不与 Java 状态混算；
2. **RUNNABLE 不被解释为正在执行 CPU**：`implies_cpu_running()` 恒 false 且有遍历断言，`io-read` 等零 CPU 占比样本被断言锁住；
3. **死锁检测具有等待环证据**：3 个环（含 3 元环）逐跳带 `thread→lock→owner` 与 dump 行号，11/11 份与 JVM 结论一致，三个反例不误报；
4. **虚拟线程与 Carrier 不混淆**：4/4/11 三集合零重叠，tid 交叠 4 例证明只能按栈帧判；
5. **GC Pause 与请求延迟证据化**：10 份样本每个停顿/堆指标带行级出处，且显式声明「无请求侧数据不得写成套延迟」。

§14.1 九项在四种收集器 + 两代日志格式上全部产出（其中 Promotion / Collector 在不适用样本上如实报 ABSENT），§14.2 八项全部有数字与反例支撑。

## 16. 架构决策建议

1. **线程状态与 CPU 语义彻底解耦**：统一性能模型里 `ThreadState` 与 `OnCpu` 必须是两个字段，禁止由状态派生 `OnCpu`；需要 CPU 证据时用 `cpu` 计数字段的**增量**（dump 只能给累计量，须跨快照相减），无数据时留空。
2. **采集命令成为线程分析的契约的一部分**：`jcmd Thread.print`（快、无 ownable）与 `jstack -l`（有 ownable、更重）分别声明能产出哪几项；解析器对缺失段落报 ABSENT，产品端据此提示「此项需 `-l` 采集」。
3. **GC 解析必须按收集器分派词汇表，而不是关键词硬匹配**：本轮三处 ZGC 差异（STW 只在相位、汇总行无毫秒、堆链带百分比）都源于按 G1 假设写代码。落进 WP-P3-006/007 的 DoD：新增收集器时必须同时新增正/反两组断言。
4. **分配速率类指标在 IR 里带「精度」标签**（下界 / 精确 / 估算），UI 与报表不得把下界当精确值展示；精确路径留给 JFR。
5. **等待图与环证据进产品契约**：环证据的数据结构（逐跳 thread/lock/owner + 行号）就是 UI 死锁视图与报告的数据源，不允许只存「线程名列表」。
6. **虚拟线程身份按栈帧判定并保留 tid 交叠断言**；未来若 JDK 输出显式 `virtual` 标记，应改为「优先用标记、缺失时退回栈帧」，两条路径都要有测试。→ **P6 已按此实现**（`vthread::parse_text` 走 `VIA_MARKER`/`VIA_STACK` 双路径，两侧都有用例；本机 JDK 21 实测无标记，因此真实臂全走栈帧，见 §17.4）。
7. **ABSENT 与 0 的区分沿用 POC-08 的三态纪律**，并与 §11.4 的部分结果标记同构：分析层输出必须能区分「没有」「算不出」「算出是 0」。

---

## 17. P6 补章：§14.3 三项补验（计划 Stage 0.3）

### 17.0 为什么要补这一章

§14.3 原轮只答了「Virtual 与 Carrier 身份不混淆」，而 §12 限制 6 明写着三件事**未验**：
Mount/Unmount 的**事件时序**、Pinning 的**持续时长**、虚拟线程×线程池的**组合语义**。
这三项是 WP-P6-002/003 的直接底座，所以上 P6 前必须拿真实 JVM 跑一次，而不是到实现阶段
边写代码边编结论。实现位置：`poc/poc-11-analysis/src/vthread_timing.rs`（内核）+
`tests/vthread_timing.rs`（21 例）+ `src/main.rs::vthread_supplement`（运行面）。
判定表标题 `POC-11 §14.3 P6 补验判定表` 已接进门禁 `18-poc-11` 步的探针串
（`run_poc` 的探针现支持 `|` 串联，同时要求 §14.4 与本章表出现），不出现就判红。

**原轮结论不改写**：§8.3、§10.3、§15 的数字仍是 `virtual.json` 单快照的结果。

### 17.1 夹具与四份快照

新增 `java/VThreadPools.java`（**不改** `VThread.java`）与 `java/collect-vp.sh`，零第三方依赖，
JDK 21.0.13.1 arm64。四段组合覆盖 §14.3 需要的载体形态：

| 构造 | 目的 |
|---|---|
| `vt-flap`：park + 平台线程每 700 ms unpark | 制造挂载/卸载振荡 |
| `vt-pinned-window`：`synchronized` 内 `sleep(PIN_SECS=12)` | 制造**已知时长**的 pinning（应用自报真值，用作独立对照） |
| `newVirtualThreadPerTaskExecutor` 跑 3 个任务 | `virtual-per-task` 容器（成员匿名） |
| `plat-worker` 固定池内启动 `vt-born-in-platform-pool` | 验「容器归属 ≠ 提交者归属」 |
| `ArrayBlockingQueue(1)` + `CallerRunsPolicy` 的有界池，由 `vt-caller-runs` 提交 | 池耗尽 + 回压组合 |
| `CompletableFuture` 链 | 跨线程回调 |

快照指纹（`fixtures/threaddump/vp-meta.txt`，采集时刻 2026-12-03）：

| 快照 | `threadDump.time` | 字节 | sha256 前缀 | 线程 | 虚拟 | 载体 | 挂载 | pinned |
|---|---|---|---|---|---|---|---|---|
| vp-1 | `03:58:47.795236Z` | 15 603 | `c72d39ec650f502e` | 22 | 7 | 4 | 1 | 1 |
| vp-2 | `03:58:50.975450Z` | 15 603 | `9df89fd957446946` | 22 | 7 | 4 | 1 | 1 |
| vp-3 | `03:58:56.114300Z` | 15 603 | `8ed1e738232f321e` | 22 | 7 | 4 | 1 | 1 |
| vp-4 | `03:59:16.244943Z` | 12 553 | `fb5d5c8a1a61644b` | 18 | 2 | 5 | 0 | 0 |

定序只用 `threadDump.time`（微秒级 UTC），**不按文件名猜顺序**：`load_sorted` 在任何一份
快照缺 `time` 键时直接返回 `Err` 让整个补验降级（用例 `load_sorted_refuses_to_guess_order_without_time`）。

### 17.2 补验之一：Mount/Unmount 事件时序

多快照差分共拿到 **7 条**状态迁移（键是 `tid + name` 复合键，不是只按 tid）：

| tid | 线程 | 迁移 | 区间宽度 |
|---|---|---|---|
| 21 | `ForkJoinPool-1-worker-1` | `CARRIER-MOUNTED → CARRIER-IDLE` | 20.131 s |
| 40 | `ForkJoinPool-1-worker-5` | `ABSENT → CARRIER-IDLE`（载体扩容） | 20.131 s |
| 23 | `vt-pinned-window` | `PINNED → ABSENT` | 20.131 s |
| 32 | `vt-born-in-platform-pool` | `UNMOUNTED → ABSENT` | 20.131 s |
| 25 / 27 / 28 | （匿名虚拟线程） | `UNMOUNTED → ABSENT` | 20.131 s |

只给**区间**不给时刻（`Transition::window_ns()`）：迁移落在 (末次旧态观测, 首次新态观测\] 内，
说「在第 8.3 s 卸载」就是编造。同时挂上 `MOUNT_ATTRIBUTION` 禁令：单份 JSON 快照只能给出
「挂载中的载体条数」，虚拟线程自己的栈里没有载体编号，所以**不得**输出「vt-X 挂在 worker-1 上」。

### 17.3 补验之二：Pinning 持续时长

`vt-pinned-window`（tid 23）在 vp-1/2/3 三份连续 pinned，vp-4 里已消失：

- `pinned_snapshots = 3`
- **下界 = 8.319 064 s**（vp-3 时刻 − vp-1 时刻；真实 pinning 只会更长）
- **上界 = 28.449 707 s**，`upper_by = thread-vanished（无法区分「pinning 解除」与「线程终止」）`
- 上界语义分两种，代码与断言都分开：`thread-vanished`（下份快照里查不到该线程）与
  `unpinned-still-alive`（还在但不再 pinned）。一直 pin 到末份则上界 **None**，不写「至今」也不写 0。

**独立对账**：应用自述 `PIN_SECS=12`，12 s 必须夹在 \[8.319 s, 28.450 s\] 里 ⇒ 成立
（`real_four_snapshot_fixture_passes_all_five_gates` 逐字断言）。差分法没有自己的真值，
这一步是唯一的可信度来源；不命中就判差分不可信。

### 17.4 身份双路径（§16 第 6 条的落地）

| 臂 | 数据来源 | 结果 |
|---|---|---|
| 栈帧臂 | 真实 vp-1..4 / virtual.json | `via_stack = 22/22`、`via_marker = 0`（JDK 21 不输出 `virtual` 键） |
| 标记臂 | 构造件（栈里**没有** `VirtualThread.run` 但显式 `"virtual": true`） | `via_marker = 3/3` |

标记存在时**优先用标记**，缺席才退回栈帧；两者矛盾时进 `anomalies` 不静默取舍，且判据是
**非对称**的：只有「标记 false 而栈里正面含 `VirtualThread.run`」才算矛盾（标记 true 而栈无
run 帧只能说明新版 JDK 改了栈形状，标记才是权威）。两条路径的用例都在
`tests/vthread_timing.rs`（`marker_path_is_preferred_when_the_jdk_emits_it` /
`marker_contradicting_stack_evidence_is_flagged_not_silently_chosen` /
`stack_path_is_used_when_the_marker_is_absent` / `real_jdk21_fixture_takes_the_stack_path_only`）。

**tid 交叠断言保留**：四快照共 13 例相邻交叠（vp-1/2/3 各 4、vp-4 1），且逐线程断言
`!(virtual && carrier)`。这条断言不许为了省事改成按 tid 区间猜身份。

### 17.5 补验之三：虚拟线程×线程池组合语义

逐容器（跨快照只取**峰值**，不累加）：

| 容器类 | 容器 | 出现快照数 | 峰值成员 | 虚拟 | 载体（其中挂载） | 平台 |
|---|---|---|---|---|---|---|
| root | `<root>` | 4 | 12 | 4 | 0 | 8 |
| platform-pool | `ScheduledThreadPoolExecutor@78308db1` | 4 | 1 | 0 | 0 | 1 |
| platform-pool | `ThreadPoolExecutor@452b3a41` | 4 | 1 | 0 | 0 | 1 |
| platform-pool | `ThreadPoolExecutor@7adf9f5f` | 4 | 1 | 0 | 0 | 1 |
| carrier-scheduler | `ForkJoinPool-1/SharedThreadContainer@228673c4` | 4 | 5 | 0 | 5（挂载 1） | 0 |
| virtual-per-task | `ThreadPerTaskExecutor@74b2bd0d` | 3 | 3 | 3 | 0 | 0 |

三条禁令全部跑通，违规 0：

1. **平台池容器内不得出现虚拟线程** ⇒ 实测 0。关键证据：`vt-born-in-platform-pool`（在
   `plat-worker` 池的代码里创建）出现在 `<root>` 容器而不是 `ThreadPoolExecutor@…` 容器
   —— 容器归属 ≠ 提交者归属；
2. **挂载中的载体只能出现在 carrier-scheduler 容器** ⇒ 成立；
3. **virtual-per-task 容器成员必须全是虚拟线程** ⇒ 3/3。其成员名全为空串，实现与断言
   都明写「空名是虚拟线程默认匿名」而不是「解析失败」。

这里藏着一个实现缺陷的修正：组合语义原先**只看末份快照**，而末份 vp-4 里
`ThreadPerTaskExecutor` 已经结束 → 表里没有这一行，「组合」退化成了「稳态收尾」。
改为逐份快照都跑禁令、计数取峰值（用例 `pool_semantics_scans_every_snapshot_not_just_the_last`
同时断言「中间某份的违规不能被末份的干净状态洗掉」）。

### 17.6 五条补验门槛

| ID | 门槛 | 结果 | 证据（实测） |
|---|---|---|---|
| V1 | 快照自带 `time` 且严格递增 | **PASS** | 4/4 份带时间，严格递增=true |
| V2 | Mount/Unmount 时序被多快照差分捕获 | **PASS** | 迁移 7 条（虚拟侧 5、载体侧 2），附 `MOUNT_ATTRIBUTION` |
| V3 | Pinning 给出时长**下界**而非点估计 | **PASS** | 下界 8.319 064 s / 上界 28.449 707 s(thread-vanished) |
| V4 | 身份双路径都有用例 | **PASS** | 标记臂 3/3、栈帧臂 22/22 |
| V5 | 容器组合语义无违规 | **PASS** | 6 个容器，平台池内虚拟线程=0，挂载只在 scheduler=true，违规=[] |

反空跑：门槛在**只有一份快照**时必须判红（用例 `gate_is_red_when_transitions_are_empty`
逐条断言 V1/V2/V3 均 false）；夹具缺失时 console 仍打表头 + `[NOT_RUN] 缺 vp-*.json`，
`overall` 降为 CONDITIONAL，补验门槛任一失败则直接 FAIL（门禁 rc=1）。

### 17.7 补章新登记的限制

1. **采样频率不足以分辨挂载周期**：夹具的 park/unpark 周期≈700 ms，快照间隔 2~5 s，
   所以拿到的迁移只能是「挂载态→空闲态」这一条粗粒度边，不是逐次挂载事件流。
   ⇒ **不得**声称能算出单次 mount 时长；WP-P6-002 若要逐次事件必须改成 JFR
   `jdk.VirtualThread*` 事件序列（本轮环境未开）。
2. **挂载归属只能给载体侧计数**（`MOUNT_ATTRIBUTION`），无法对齐「哪个虚拟线程在哪个载体上」。
3. **`virtual` 标记在本机 JDK 21 不存在**，标记臂只能在构造件上验；新版 JDK 的真臂需补采。
4. **JDK 25 臂不可测**（本机只 Temurin 21 arm64 + JDK 8 x86_64），不写「兼容新版 JDK」。
5. **`ABSENT` 不等于「已结束」**：`ABSENT → *` 与 `* → ABSENT` 都只能说明「这份快照里查不到」，
   无法区分未创建与已终止；上界语义 `thread-vanished` 就是为这个歧义而设。
6. **`threadCount: 0` 的空容器不进入容器表**（快照里不列成员），报告明写「不可见」而不是算 0。

### 17.8 补章期间发现并修掉的两个真实缺陷

| 缺陷 | 发现方式 | 后果如果不修 |
|---|---|---|
| `VirtualThread.parkNanos` 没被当作已卸载（只认 `park(`） | 统计真实夹具的栈帧词频：vp-1 里 `parkNanos` 出现 **6 次** | 6 条定时等待的虚拟线程全被读成 `BUSY(推断)`，「未挂载数」系统性偏低，WP-P6-002 的挂载率统计失真 |
| ISO 时间解析的 `Z` 后缀处理错（小数段含 `Z` 、无小数时秒段残留 `Z`） | 新增用例 `iso_time_matches_independently_computed_epoch` 直接打红 | `dump_time_ns` 全为 None ⇒ 定序降级、时长全 ABSENT，而「有 time 键」看起来又像是成功 |

时间换算的 6 个期望值全部由 **Python `datetime` 独立算出**（含闰日、非闰世纪年 2100、
单位小数 `.5` = 5e8 ns），不是抄实现的返回值；实现用 Hinnant `days_from_civil` 逐年算，
**不写硬编码天数常数**，并补了 `days_in_month` 拒掉 `2 月 30 日` 这类静默顺延。

### 17.9 补章结论

**§14.3 的三项补验全部成立（PASS_WITH_LIMITATIONS，限制见 §17.7 六条）**：
时序能从多快照差分里拿到（但只能到载体侧粗粒度）；pinning 能给区间下界且被应用自述
12 s 独立对账夹住；虚拟线程×四种线程池的组合语义在三条禁令下零违规；身份双路径都有用例。
据此解除入口封锁点 ④，WP-P6-002/003 可以进 READY。

证据面：`cargo test -p poc-11-analysis` = **43 lib + 21 integration 全绿**；
`cargo clippy --all-targets -- -D warnings` 与 `cargo fmt --check` 零输出；
`run` 的 rc=0，补验表与 §14.4 同源落 `poc/reports/data/POC-11-console.txt`（已脱敏）。

---

### 附：证据文件清单（§22.3）

| 文件 | 内容 |
|---|---|
| `poc/reports/data/POC-11-console.txt` | 逐样本九项 + §14.2 八项 + 环证据 + 虚拟线程 + 五门槛（已脱敏） |
| `poc/reports/data/POC-11-analysis.json` | 同一批数据的 JSON（与 console 同源） |
| `poc/poc-11-analysis/fixtures/meta.txt` | 每个样本的采集命令、行数、字节、sha256 前缀、JVM 自报死锁结论、ownable 计数 |
| `poc/poc-11-analysis/fixtures/gc/*.log` | 10 份真实 GC 日志（G1/Serial/Parallel/ZGC + JDK 8 传统格式） |
| `poc/poc-11-analysis/fixtures/threaddump/*.txt`、`virtual.json` | 11 份线程 dump（含 jstack -l 对照、lifecycle 双快照）与虚拟线程 JSON |
| `poc/poc-11-analysis/fixtures/threaddump/vp-{1..4}.json` + `vp-meta.txt` | **P6 补章**四份带时间快照与应用侧真值（PIN_SECS、tid、sha256） |
| `poc/poc-11-analysis/java/VThreadPools.java`、`java/collect-vp.sh` | **P6 补章**负载与采集脚本（可复跑，零第三方依赖） |
| `poc/poc-11-analysis/src/vthread_timing.rs` | **P6 补章**内核：定序/迁移/pin 区间/容器禁令/五门槛 |
| `poc/poc-11-analysis/java/*.java`、`java/collect.sh` | 负载程序与采集脚本（可复跑） |
| `poc/poc-11-analysis/src/*` | 被测解析与分析代码（原轮 42 条单元断言；P6 补章后 lib 43 + integration 21） |
| `poc/poc-11-analysis/tests/vthread_timing.rs` | **P6 补章** 21 例（含反空跑、反伪闭合、独立时间基准） |
