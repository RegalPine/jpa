# POC-14 实验报告：在线诊断安全与开销验证 —— A 臂（不启用诊断）、B 臂（启用低开销监控）、F 臂（Thread Dump）、C 臂（JFR）与 G 臂（Heap Dump）

> 依据 `JPA-09-004《技术验证与 PoC 计划》.md` §17 执行，报告结构遵循 §22.1，结论分类遵循 §22.2，
> 证据要求对应 §22.3。
>
> **§17.2 设计了七臂（A~G），本文件交 A、B 两臂（Stage 4）、F 臂（Stage 5 补验，§9.6）、C、G 两臂（Stage 6 补验，§9.7/§9.8）与 E 臂（Stage 7 补验，§9.9/§10.3）。**
> 六臂已测；**只有 D（CPU Profiler）按入口 **D-107/O6** 在 P7 范围外**（本机无 async-profiler/perf、dtrace 受 SIP）。
> 本文件在 §8.1 逐行标归属与「不做」的理由，而不是留空 —— 留空会被读成「通过」。
> **C/G 两臂的被测通道是 JDK 自带的 `jcmd`，本身不依赖本项目的采集件**（⇒ 严格说它们不必等到
> Stage 6 才能跑，只是「对照实现与取证同轮」才使那些形状能被当场回测；登记为入口 **D-184**）。
> **§17.5 的八项安全实验到 Stage 7 交了两层：代码级端到端九条用例（八项逐项一个）+ 真 JVM 侧的 E1/E2/E3**，
> 但**其余五项（未授权/超预算/取消/超时/磁盘）没有真机实验** ⇒ 本报告仍不得声称「已验证在线诊断的安全性」，
> 只能声称「已量化默认频率 JMX 监控与动态方法追踪的开销，且八项中的三项在真 JVM 上成立」。
>
> §17.6 的禁令是本轮写作的硬约束：「不得在没有测量结果的情况下宣称某种诊断方式适合所有
> 生产环境」——所以 §9 对每一项未测指标都给「未测 + 原因 + 归属 Stage」，对每一项测了但
> 分辨力不足的指标都给「不可判定」而不是一个好看的百分比。
>
> 本轮最重要的一件事：**整窗对照会造出假信号。** 全窗算出的 GC Frequency 是 +9.98 %，
> 把两臂裁到监控实际覆盖的同一段之后是 **-0.1 %**（§9.2）——那 9.98 % 完全是「B 臂被监控
> 45 s、A 臂白跑 65 s」的窗口不齐造成的。不做同窗裁切就会把噪声写成开销结论。

## 1. 基本信息

| 项目 | 内容 |
|---|---|
| PoC ID | POC-14 |
| 实验名称 | 在线诊断安全与开销验证（§17.1：验证在线诊断对目标 JVM 和宿主环境的影响） |
| 本轮范围 | §17.2 七臂中的 **A（不启用诊断）与 B（启用低开销监控）**（Stage 4）+ **F（执行 Thread Dump）**（Stage 5 补验，§9.6）；§17.3 十二项指标里可测的 10 项（第 12 项已由 F 臂补齐）；**E（动态方法追踪）**（Stage 7 补验，§9.9/§10.3）—— §17.5 八项交九条代码级端到端用例，真 JVM 侧交 E1/E2/E3 三形 |
| 规范依据 | JPA-09-004 §17.1~§17.6、§22.1~§22.3；JPA-03-002 §8.1/§8.2/§8.4/§13；JPA-03-004 §5；计划 §Stage 4 / §Stage 5 |
| 执行版本 | A/B 臂：git `b594d95`（P7 Stage 3）+ Stage 4 工作区，被测件 `crates/collector-jmx`（7 模块 + `java/com/jpa/bridge/JmxBridge.java`）+ 夹具 `poc/poc-13-jvm-online/java/OnlineTarget.java`；**F 臂**：Stage 5 工作区，被测件 `crates/collector-attach`（`thread_dump.rs` 双通道）+ 夹具 `crates/collector-attach/java/com/jpa/smoke/LockTarget.java`；**C/G 臂**：Stage 6 工作区，被测通道是 JDK 自带 `jcmd`（独立证人），对照实现 `crates/collector-jfr/src/{command,recording,policy_templates,heap_dump}.rs`；**E 臂**：Stage 7 工作区（git `00a2536` + 本轮），被测件 `crates/agent-jvmti/src/jvmti_agent.c`（JVMTI C 胶水，两臂分别编 arm64 / x86_64）+ 线格式另一侧 `crates/diagnostics/src/ingestion/receiver.rs` + 夹具 `poc/poc-14-diag-safety/java/TraceTarget.java`（**同一份源 `-g` / `-g:none` 两编**） |
| 执行时间 | 2026-12-04（A/B 臂）/ 2026-12-04（F 臂两臂补跑）/ 2026-12-04（C/G 臂两臂，run3）/ **2026-12-05（E 臂两臂，含 D-211 修复后的复跑）** |
| 负责人 | 数据基础设施方向（P7 Stage 4 / WP-P7-003 / WP-P7-005；F 臂归 WP-P7-009；**C 臂归 WP-P7-008、G 臂归 WP-P7-010；E 臂归 WP-P7-011（agent）/ WP-P7-012（安全八项）**） |
| 测量件 | `poc/poc-13-jvm-online/measure-jmx-arm.sh`（A/B 对照 + 同窗派生）、`poc/poc-13-jvm-online/measure-host-side.sh`（宿主侧进程族足迹）、`crates/collector-attach/java/smoke.sh`（**F 臂：5 轮 × 2 通道逐次计时**）、**`poc/poc-13-jvm-online/jfr-arms.sh`（C/G 臂：逐条 jcmd 记 rc + 墙钟 + 原文，并附 chunk 表探针与产物登记）**、**`poc/poc-14-diag-safety/`（E 臂：cargo 二进制，六臂形状 + 逐样本 `java-*`/`time-*` 件，写盘出口自行脱敏）** |
| 样本量 | A/B 各 2 次 × 70 s 目标寿命（监控覆盖其中 45 s）+ 预热 1 次 20 s 丢弃；宿主侧另 2 次 × 45 s、逐 500 ms 采样共 146 个有效样本；**F 臂两台 JDK × 5 轮 × 2 通道 = 20 个样本**；**C 臂两台 JDK × 13 条 jcmd = 26 次调用（每台 JVM 一个新进程，预热 20 s 丢弃）**；**G 臂两台 JDK × 8 条 `GC.heap_dump` = 16 次调用（含 6 类失败形状）**；**E 臂两台 JDK × (3 台 E 臂 + 3 开销臂 × reps) = 42 台 JVM**（reps：21 取 7、8 取 5；计时区 100 000 次调用 + 25 000 次预热），两侧各 **48 条判据零未成立** |
| 结论 | **CONDITIONAL**（开销/可得性画像覆盖 A/B/C/E/F/G 六臂与 JDK 21/8 两档；D 臂在 P7 范围外；§17.5 八项只有三项有真 JVM 实验，见 §12） |

## 2. 技术假设

| 编号 | 技术假设 | 验证方式 | 结果 |
|---|---|---|---|
| A1 | 按 §8.1 默认频率开启 JMX 监控不会显著降低目标吞吐 | 同一份字节码、同一 `-Xmx128m`、串行跑 A/B 各 2 次，比 ops/s | **不可判定**：同窗差 -1.07 %，但 B 臂 run-to-run 离散（38.48↔40.77，5.9 %）大于臂间差，A 臂离散只有 0.2 % ⇒ 只能说「未观察到超出噪声的吞吐损失」（§9.2） |
| A2 | 监控不改变目标的 GC 行为 | 比 GC 次数/s 与 GC 时间/s | **同窗成立、全窗假信号**：同窗 0.0751 vs 0.0750 次/s（-0.1 %），全窗却是 +9.98 %；GC 时间绝对量 A 5 ms vs B 15~23 ms，但窗口内只有 5~6 次事件，**分辨率不足以支撑任何百分比结论**（§9.2） |
| A3 | 开启 JMX 远程管理会在**目标进程内**引入常驻成本 | 目标侧 `STATS` 自报线程数 + `/usr/bin/time -l` 峰值 RSS | **成立且是本臂最大的一项**：线程 +4~5（末行 10→14），峰值 RSS 132.2→169.1 MB（**+27.9 %**，2/2 复现，run 间离散 0.25 %）；heap_max 未变，故增量不来自堆（§9.4） |
| A4 | 监视器自身足够轻 | `ps` 逐 500 ms 采进程族同一时刻 RSS 合计 | **成立，但要拆成两半看**：Rust 侧 `live_smoke` 只有 **6.5~6.6 MB**，Java 桥子 JVM **69.6~69.7 MB**，占族峰值 **91.3 %**。宿主成本几乎全在桥上（§9.5） |
| A5 | 背压与超时会保护目标，不会让采集拖垮被测 JVM | 监视侧 poll 逐次计时 + `dropped`/`reasons` | **成立**：45 次 poll 全部返回，单次最长 50/56 ms，累计 238/298 ms（占 45 s 的 0.5~0.7 %）；4 条请求被背压挡下并逐组披露，没有一条静默丢失（§10） |
| A6 | `getProcessCpuLoad()` 可以直接当 CPU Usage 用 | 与单调计数器 `getProcessCpuTime` 的窗内增量交叉核对 | **不成立**：gauge 说 A 38.28 % > B 29.89 %，计数器说 A 25.68 < B 36.17 ms/s —— 两者**方向相反**；且 A 臂出现过 `cpu_pct=147`（>100 %）的越界样本。结论：CPU Usage 必须走计数器口径（§9.1） |

## 3. 实验目标

对应 §17.1 与 §17.6 的逐条化：

1. 用**同一个应用、同一份工作负载、同一组 JVM 参数**做出 A/B 对照，而不是拿两次独立运行的
   表面数字相比（§17.4 前四条）。
2. 交出 §17.3 列出的十二项指标：**测了的给数，没测的给原因和归属 Stage**，不允许静默省略。
3. 把「对宿主环境的影响」拆到进程粒度：Rust 侧与 Java 桥侧各占多少（§17.1 的「宿主」是
   两个进程，不是一个）。
4. 给出足以支撑 §17.6「开销画像」的复现证据：每次运行的原始 `STATS`、`time` 报告、
   监视侧 JSON、逐 500 ms 的 RSS 采样全部落盘，汇总只是对这些文件的一次 awk 计算。
5. **不**宣称任何诊断方式适合生产环境——本臂连安全实验都没跑，没资格下这个结论。

## 4. 实验环境

来自 `poc/reports/data/POC-13-env.json`（测量脚本自动落盘）：

| 项目 | 值 |
|---|---|
| OS | Darwin 26.7.3（macOS，arm64） |
| CPU | Apple M1，8 逻辑核（`hw.logicalcpu = 8`；CPU Usage 归一用的就是这个数） |
| JDK | OpenJDK 21.0.13.1（Temurin，arm64）——目标 JVM 与桥 JVM 同一个 home |
| Rust | `rust-toolchain.toml` 钉住的 toolchain + `cargo --offline`（workspace `target/release/examples/live_smoke`，**release 构建**） |
| git | `b594d95` + Stage 4 未提交工作区（`git_dirty_entries` 已记进环境档） |
| JVM 参数 | 目标 `-Xmx128m`，两臂逐字相同；夹具 `OnlineTarget` = 4 等待线程 + 1 忙等 + 1 分配线程 + direct buffer |
| 字节码 | 两臂同一份 `OnlineTarget.java` 同一次 `javac -Xlint:all -encoding UTF-8` 产物 |
| 采样周期 | 目标自报每 5 s 一行 `STATS`（对上 §8.1 的 5 s 最快组） |

**为什么 A/B 只用 JDK 21**：JDK 8 臂在本机走 Rosetta（x86_64 翻译层），它自己的 CPU 时间
就带着翻译开销，拿它做 CPU/吞吐对照会把 Rosetta 算进监控开销里。JDK 8 参与的是
**功能面**验证（POC-13 §8.2 的逐项七态表），不是**开销面**验证——这是刻意的口径选择而非遗漏。

## 5. 实验数据

| 数据件 | 路径 | 说明 |
|---|---|---|
| A 臂原始自报 | `poc/reports/data/POC-14-A-arm-run{1,2}.txt` | 每 5 s 一行 `STATS`（t/ops/cpu_ms/cpu_pct/alloc_bytes/gc_count/gc_ms/heap_used/heap_max/threads）+ 首行 `SELF pid=` |
| B 臂原始自报 | `poc/reports/data/POC-14-B-arm-run{1,2}.txt` | 同上，形状与列完全一致 |
| B 臂监视侧 JSON | `poc/reports/data/POC-14-B-arm-run{1,2}-monitor.json` | `live_smoke --defaults --json` 出口：rounds/polled/ledger/dropped/poll 计时/逐族点数/逐族实例数/语义分布/全部披露 |
| B 臂监视侧资源 | `poc/reports/data/POC-14-B-arm-run{1,2}-monitor-time.txt` | `/usr/bin/time -l` 原样输出 |
| 逐 run 原始量 | `poc/reports/data/POC-14-B-arm-runs.tsv` | A/B 各 2 行（B 行另带监视侧 5 列），汇总的唯一输入 |
| A/B 汇总 | `poc/reports/data/POC-14-B-arm.txt` | 由上面两个文件重算生成，含 §17.3 整窗表、同窗可比表、未测项、未跑臂清单 |
| 宿主侧逐样本 | `poc/reports/data/POC-14-host-side.tsv` | 146 行：`run / sample_ms / 族 RSS 合计 KB / 成员数 / rust KB / bridge KB / 目标 KB` |
| 宿主侧汇总 | `poc/reports/data/POC-14-host-side.txt` | 族峰值/均值、分项峰值、桥占比 |
| 环境指纹 | `poc/reports/data/POC-13-env.json` | 含 `arms_measured: [A-no-monitor, B-default-monitor]` 与 `arms_pending: [C-jfr, D-cpu-profiler, E-dynamic-method-trace, F-thread-dump, G-heap-dump]`。**本件是 Stage 4 的指纹**，因此 F 仍列在 pending（当时确实未跑）；F 臂自己的指纹在 `POC-13-arms-{jdk21,jdk8}.json` 的 `environment` 段。另：该件首跑落盘时**不是合法 JSON**（`java -version` 自带双引号未转义，且 `arms_*` 写的是一套与 §17.2 无关的臂名），已于本轮修复并把转义 + 写完即验加进生成脚本（⇒ 入口 **D-165**） |
| **F 臂逐轮数据** | `poc/reports/data/POC-14-F-arm-{jdk21,jdk8}.txt` | `smoke.sh` 从 `thread_dump_live --nocapture` 抽的三行（F 臂开销 / 自持锁注入 / 真机虚拟线程可见性），已脱敏；完整跑日志 `POC-13-threaddump-{jdk21,jdk8}.txt` |
| 执行脚本 | `measure-jmx-arm.sh`、`measure-host-side.sh`、`crates/collector-jmx/java/smoke.sh`、**`crates/collector-attach/java/smoke.sh`（F 臂）** | §22.3「执行脚本」 |

## 6. 实验方法

1. **固定条件**（§17.4 前四条）：两臂跑同一份字节码、同一个 `-Xmx128m`、同一宿主 JDK、
   同一个串行队列——**两臂绝不并发**，并发会让两个 JVM 抢核，CPU 项立刻不可比。
2. **预热**：正式计数前先跑一次 20 s 目标，结果整段丢弃（JIT、类加载、第一次 GC 的
   冷启动全在那一段里）。
3. **A 臂**：`/usr/bin/time -l java -Xmx128m OnlineTarget 70000`，没有任何外部连接者。
4. **B 臂**：同样起一个 70 s 的目标，等它自报 `SELF pid=` 后起
   `live_smoke --defaults --pause-ms 1000 --rounds 45 --json …`，监控覆盖目标寿命的前 45 s。
   `--defaults` 的含义是**不压间隔、不关抖动**——即 §8.1 的默认建议频率画像，
   这正是 §17.2 B 臂「启用低开销监控」要问的东西。
5. **目标侧数据一律从目标自己嘴里读**（§10 的取舍）：若由监视器去读
   `java.lang:type=OperatingSystem` 的 CPU/分配量，采集器自己的失败会被混进被测对象的
   表现里——桥读不到时数字凭空变小，而那恰好是本 Stage 已经修过的缺陷形状。
6. **同窗裁切**：两臂的 gauge 与速率都只取目标 `t ∈ [5 s, 48.9 s]` 的行（48.9 = 3 s attach
   延迟 + 监视器实测 real 时间）。A 臂没有监控也必须裁到同一段，否则比的是两段不同的寿命。
7. **宿主侧进程族**：`measure-host-side.sh` 逐 500 ms `ps` 一次，把同一时刻的
   `live_smoke` 与 `JmxBridge` 的 RSS **相加**再取峰值。不能用 `getrusage` 的 maxrss——
   它是「父与其已等待子进程里的最大值」而非合计。本臂实测证实了这一点：`time -l` 回
   72 941 568 B = **69.6 MB**，恰好等于桥自己的峰值，而同一时刻两项相加的族峰值是
   **76.4 MB** ⇒ 只拿 `time -l` 会低报 8.9 %（低报的正是 Rust 侧那 6.6 MB）。
8. **收尸**：每轮结束 `pgrep -f com.jpa.bridge.JmxBridge` 断言残留为 0（4/4 次为 0）。

## 7. 实验参数

| 参数 | 值 | 出处 |
|---|---|---|
| 目标寿命 | 70 s（监控 45 s + 收尾余量 10 s + 预热） | `ARMS_SECONDS=60`；监视必须比目标早退，否则断线会混进测量 |
| 采样组间隔 | JvmBasics 10 s / Cpu 5 s / Heap 5 s / MemoryPool 10 s / GC 5 s / ThreadCount 5 s / ClassLoading 10 s / BufferPool 10 s；ThreadDetail、Extension 按需 | JPA-03-002 §8.1，用例 `section_8_1_intervals_match_the_spec_table` 逐行钉住 |
| 在途上限 | 4（`OnlineBudget::DEFAULT_PARALLELISM`） | §8.2；**禁**用 `available_parallelism()`（计划 §Stage 4 硬条件） |
| 单次请求超时 | `Timeouts::default()`（桥侧 read 10 s） | §8.4 |
| 抖动 | 开启（`Jitter::default()`，即 `--defaults` 不关） | §8.3；关抖动只属于冒烟臂，不属于开销画像臂 |
| 目标自报周期 | 5 000 ms | 夹具常量，对上 §8.1 最快组 |
| 宿主侧采样周期 | 500 ms | `HOST_SAMPLE_MS` |
| 重复 | A/B 各 2 次；宿主侧另 2 次 | §17.4「重复实验」；**下节会说明 2 次为什么不够** |
| 预热 | 20 s，整段丢弃 | §17.4「进行预热」 |

## 8. 实验结果

### 8.1 §17.2 七臂执行状态（逐行给归属，不留空）

| 臂 | §17.2 原文 | 本轮 | 依据 / 归属 |
|---|---|---|---|
| A | 不启用诊断 | **已测（2 次）** | `POC-14-A-arm-run{1,2}.txt` |
| B | 启用低开销监控 | **已测（2 次 + 2 次宿主侧）** | §8.1 默认频率；`POC-14-B-arm-run*` + `POC-14-host-side.*` |
| C | 启用 JFR | **已测（两代 JDK）** | Stage 6 `collector-jfr`；数据 `POC-14-C-arm-{jdk21,jdk8}{,-calls,-stats}.txt/.tsv`，画像见 **§9.7** |
| D | 启用 CPU Profiler | **不做（P7 范围外）** | 入口 **D-107/O6**：本机无 async-profiler/perf，dtrace 受 SIP；不是「跳过」而是无该 crate |
| E | 启用动态方法追踪 | **已测（两代 JDK）** | Stage 7 `agent-jvmti`（JVMTI C 胶水，见 D-108）；数据 `POC-14-E-arm{,-jdk8}/`，画像见 **§9.9** |
| F | 执行 Thread Dump | **已测（两代 JDK）** | Stage 5 `collector-attach` 双通道；数据 `POC-14-F-arm-{jdk21,jdk8}.txt`，画像见 **§9.6** |
| G | 执行 Heap Dump | **已测（两代 JDK）** | Stage 6 `heap_dump.rs` 四段；数据 `POC-14-G-arm-{jdk21,jdk8}{,-calls,-artifacts}.txt/.tsv`，画像见 **§9.8** |

### 8.2 一句话结论

默认频率 JMX 监控**没有可观察到的吞吐损失**，代价集中在三处：目标进程常驻
**+4~5 线程 / +27.9 % 峰值 RSS**、目标 CPU 时间 **+40.9 %（同窗，但绝对量只有 0.13 个百分比点的 8 核算力）**、
宿主侧每开一个会话常驻 **≈ 76 MB（其中 91 % 是 Java 桥子 JVM）**。
动态方法追踪（Stage 7 的 E 臂）则相反：**代价不在探针而在「事件开着」**——未命中臂已把计时区
放大 139 倍（21）/ 24 倍（8），与探针无关的忙等循环吞吐掉到 1/36~1/41，而命中臂每条事件的净增
只有 ≈ 66.5 ns（21）/ ≈ 200 ns（8）⇒ **方法级追踪只能短时定点，不得常驻**（§9.9）。

## 9. 性能数据

### 9.1 §17.3 十二项逐项

| # | §17.3 指标项 | A 臂 | B 臂 | 差值 | 判定 |
|---|---|---|---|---|---|
| 1 | CPU Usage | 0.32 %（0.0257 核） | 0.45 %（0.0362 核） | **+40.9 %** | 已测·计数器口径（同窗）；绝对量 ≈ 0.011 核，量级上无碍 |
| 2 | CPU Time | 25.68 ms/s（同窗）/ 25.3（整窗） | 36.17（同窗）/ 31.9（整窗） | 同窗 +40.9 %，整窗 +26.1 % | 已测；方向 2/2 复现，幅度随窗口口径变，两个都给 |
| 3 | Allocation Rate | 4.7 MB/s | 4.6 MB/s | -1.39 % | 已测·噪声（逐 run 4.65/4.65 vs 4.50/4.67） |
| 4 | Heap Usage | 均值 36.4 MB，峰值 70.4 MB | 均值 40.0 MB，峰值 73.7 MB | 均值 +9.9 % | 已测·**不可作结论**：锯齿堆 + 5 s 采样，均值差由 GC 时相决定；`heap_max` 两臂恒 134 217 728（`-Xmx128m` 未被动摇） |
| 5 | GC Frequency | 0.0751 次/s（同窗）/ 0.0769（整窗） | 0.0750（同窗）/ 0.0846（整窗） | 同窗 **-0.1 %**，整窗 +9.98 % | 已测·整窗差是**窗口不齐的假信号**，只有同窗数可用 |
| 6 | GC Pause | 0.08 ms/s（同窗） | 0.26 ms/s（同窗） | +225 %（比值） | 已测但**分辨率不足**：45 s 窗内 GC 总时间 A 5 ms / B 15~23 ms，事件数 5~6，`gc_ms` 是整数毫秒 → 只报绝对量，比值不得当结论 |
| 7 | Throughput | 40.24 ops/s（同窗）/ 40.4（整窗） | 39.81（同窗）/ 39.6（整窗） | -1.07 %（同窗） | **不可判定**：B 臂 run 间离散 5.9 % > 臂间差；A 臂离散 0.2 % |
| 8 | Request Latency | — | — | — | **仍未测**：`OnlineTarget` 不是请求型负载，没有端到端请求；Stage 7 的 E 臂给的是**诊断操作自身的持续时间**（`stop_wait_us`、jcmd 往返，§9.9），不是请求延迟 |
| 9 | P50/P95/P99 | — | — | — | **未测**：同上；本轮 poll 延迟只给到 count/total/max（§9.3），45 个样本算 P99 是自欺 |
| 10 | JVM Process Memory | 目标峰值 RSS 132 218 880 B（126.1 MB） | 目标峰值 RSS 169 082 880 B（161.2 MB） | **+27.9 %** | 已测·本臂最强信号（2/2 复现，run 间离散 0.25 %）；宿主侧另算，见 §9.5 |
| 11 | 文件 I/O | — | — | — | **Stage 6 已交（C 臂）**：一次 `JFR.dump` 写 360 030 B（21）/ 395 864 B（8），一次 `GC.heap_dump` 写 4 206 297 B（21）/ 1 611 943 B（8）——都是**单次批量写**而非持续写入，故仍不构成「稳态 I/O 开销」；`JFR.start` 无 filename 时的默认落点 `hotspot-pid-*.jfr` 两臂均**未产生**（见 §9.7）。详见 **§9.7/§9.8** |
| 12 | 诊断操作持续时间 | — | B 臂 45 次 poll：累计 238/298 ms，单次最长 50/56 ms；**F 臂 Thread Dump 均值 91 ms（21）/ 242 ms（8），最慢 98.99 / 255.24 ms** | — | 已测（poll 部分见 §9.3，Thread Dump 部分见 §9.6）；**C 臂 13 条 jcmd 均值 160.7 ms（21）/ 343.2 ms（8），G 臂 8 条均值 123.5 ms（21）/ 282.2 ms（8）**，见 §9.7/§9.8 |

### 9.2 整窗 vs 同窗：为什么必须给两栏

| 指标 | 整窗差值 | 同窗差值 | 读法 |
|---|---|---|---|
| GC Frequency | +9.98 % | **-0.1 %** | 整窗值把 B 臂没被监控的后 16 s 也算进去，两臂那一段的 GC 计数恰好差 1 次 → 纯窗口假象 |
| CPU Time | +26.1 % | **+40.9 %** | 同窗才是真实开销口径：监控的成本只落在被监控的那 45 s 里，整窗算法把它稀释了 |
| Throughput | -2.02 % | -1.07 % | 两栏都小于 B 臂自身 run 间离散 → 都只能判「未观察到」 |
| Heap Usage | （整窗均值 38.9 vs 36.8，A 反而更高） | +9.9 % | 两栏方向相反 ⇒ 这类 gauge 在 5~6 个 GC 周期的样本上根本不具判据 |

结论口径固定为：**counter 类用同窗值做结论，gauge 类在本样本量下不做结论。**

### 9.3 逐 run 复现性（§17.4「重复实验」的实际效果）

| run | 臂 | 窗口 | ops/s | CPU ms/s | alloc MB/s | GC 次 | GC ms | 线程末行 | 目标峰值 RSS |
|---|---|---|---|---|---|---|---|---|---|
| 1 | A | 65 019 ms | 40.48 | 23.81 | 4.65 | 5 | 5 | 9 | 132 055 040 |
| 2 | A | 65 020 ms | 40.40 | 26.87 | 4.65 | 5 | 5 | 10 | 132 382 720 |
| 1 | B | 65 019 ms | 38.48 | 27.64 | 4.50 | 5 | 15 | 14 | 169 295 872 |
| 2 | B | 65 044 ms | 40.77 | 36.25 | 4.67 | 6 | 23 | 14 | 168 869 888 |

- 复现得极好：**目标峰值 RSS**（A 离散 0.25 %、B 离散 0.25 %）、线程数（B 恒 14）。
- 复现得一般：**CPU 时间**（B 的 27.64 与 36.25 差 31 %）——所以 §9.1 给的是「方向 2/2 复现，
  幅度随口径变」而不是一个孤零零的百分比。
- 复现不了：**吞吐**（B 的两个 run 一个低于 A、一个高于 A）。
- **2 次重复只够发现「哪些量稳定」，不够给出置信区间**——这是 §12 第 4 条限制的来源。

### 9.4 目标侧开销归因

B 臂目标进程多出来的资源必须解释清楚，否则「+27.9 % RSS」会被读成「采集器吃掉内存」：

- 桥的 attach 走 `HotSpotVirtualMachine.attach(pid)`，这会在**目标 JVM 内**装载 management
  agent（MBean server + JMX/RMI 连接线程）——线程从 10 涨到 14 正是这一族线程，
  它们不在监视器侧，**在目标侧**。
- 因此这 +36.9 MB 属于「目标为提供远程可观测性付出的常驻成本」，与 JPA 用不用 Rust 无关：
  换成 `jcmd`/`VisualVM` 连同一台目标，同一族 agent 也会被装载。
- 堆不是来源：`heap_max` 两臂相同、heap 均值差只有 3.6 MB 且方向不稳。
  余下 ≈ 33 MB 落在类元数据 + agent 的 native 缓冲 + 多出来的 GC 驻留上；
  **本夹具无法把这四项拆开**（拆它需要 `-XX:NativeMemoryTracking` 臂，登记进 §14 备选方案）。

### 9.5 宿主侧开销（§17.1 的「宿主环境」）

| 量 | run 1 | run 2 | 口径 |
|---|---|---|---|
| 进程族同刻 RSS 峰值合计 | 77 920 KB（76.1 MB） | 78 192 KB（76.4 MB） | `ps` 逐 500 ms，同一时刻相加 |
| 其中 `live_smoke`（Rust） | 6 656 KB（6.5 MB） | 6 800 KB（6.6 MB） | 取峰值那一刻的同样本值 |
| 其中 `JmxBridge`（Java 子 JVM） | 71 264 KB（69.6 MB） | 71 392 KB（69.7 MB） | **占族峰值 91.3 %** |
| 对照：`/usr/bin/time -l live_smoke` | 69.6 MB | 69.8 MB | 等于**桥的峰值**而不是族合计 ⇒ 低报 8.7~8.9 %（§6 第 7 条） |
| 族均值（146 个样本） | 72 780 KB（71.1 MB） | — | 均值比峰值更适合做容量规划 |
| Rust 侧 CPU（user+sys） | 0.76 s / 45.91 s real = **1.66 % 单核** | 0.87 s / 45.89 s = **1.90 %** | 折合 0.21~0.24 % 的 8 核算力 |
| 桥 JVM CPU | **未量** | **未量** | `time -l` 只套在 Rust 父进程上，见 §12 第 5 条 |
| 同时在族进程数峰值 | 2 | 2 | 没有多余子进程，收尾归零 |

**这是本臂第二条真正影响架构的读数**：一个在线 JMX 监控会话在宿主上 ≈ 76 MB，
而 Rust 侧只占 8.7 %——「用 Rust 写采集器所以很轻」这个直觉在**进程足迹这一维不成立**，
因为桥必须是一个 JVM。多目标场景下它是**每会话线性相加**的（N 台 = N × 76 MB），
除非改成单桥多目标复用（§14/§16 第 2 条）。

### 9.6 F 臂（执行 Thread Dump）的开销画像（Stage 5 补验）

**口径先说清**：A/B 臂是「过一次监控 vs 不过」的**对照**，F 臂不是——它没有「不执行
Thread Dump」的对照组（一台没被 dump 的 JVM 不会因此多出一条可比指标），所以这里给的是
**单次诊断操作的绝对代价**而不是百分比。拿它算「相对 B 臂 +X %」是一个口径错。

| 量 | JDK 21（arm64） | JDK 8（x86_64，Rosetta） | 口径 |
|---|---|---|---|
| 样本数 | 10（5 轮 × 2 通道） | 10（5 轮 × 2 通道） | `JPA_TD_ROUNDS=5`；`absent` 两臂均为 **0**（10/10 成功） |
| 单次均值 | **91 ms** | **242 ms** | `SeriesCost::mean_millis()` = 累计耗时 / 样本数 |
| 最慢一轮 | **98.99 ms** | **255.24 ms** | 均值与最值只差 8~13 ms ⇒ 在本样本量下无长尾 |
| 累计正文 | 169 292 B（人均 16 929 B） | 106 275 B（人均 10 627 B） | 5 轮两通道正文相加 |
| 10 次合计挂钟 | ≈ 0.91 s | ≈ 2.42 s | 目标寿命内被占用的采集时间 |
| 夹具 | `LockTarget`（持 `java.util.concurrent` 锁 + 自报 holder 数） | 同 | 不同于 A/B 的 `OnlineTarget`，故两臂**不可直接比大小** |

三个必须随数字一起说的结论：

1. **F 臂最大的负面结论不是开销，是可见性**：真机 `Thread Dump` 列出的虚拟线程是 **0 台**
   （目标自述 4 台），jdk 21 只有 1 行「载体辅助」字样（`"VirtualThread-unparker"`）。
   两臂均为 0。所以「拿 Thread Dump 看异步/虚拟线程」在本代 JDK 上不成立（入口 **D-160**
   把计数判据收窄为线程块首行的独立 `virtual` token，就是为了不让这 1 行字样假报成「1 台可见」）。
2. **开销本身有两套独立读数且同阶**：产品侧（`collector-attach` 自己计时）91 / 242 ms，
   POC-13 第二套实现（`jcmd`/`jstack` 外部进程整体墙钟）176 / 324 ms（`POC-13-arms-*.json` 的
   `thread_dump.mean_millis`）。后者含 JVM 启动开销（每次 fork 一台新 `jcmd`），前者复用会话，
   **因此只能判「同阶且自洽」，不能拿 91 ms 去推翻 176 ms**。
3. **快照会含目标上其它线程的噪声**（D-161）：jdk 21 臂「目标自述 holder 2 台，快照持有 3
   条，多出的一条是 `RMI TCP Accept-0`」，jdk 8 臂则是 2 条无多余——**同一份代码不同臂结果不同**，
   所以「持有条目数 == 负载 holder 数」不能当断言，只能当披露。

按 §17.6 的禁令，本节只能写到「一次双通道 Thread Dump 在本机两台 JVM 上分别花费 91 ms / 242
ms」为止。**不得**由此得到「Thread Dump 开销低、可高频用于生产」：本臂没有扫过频率-代价
曲线（要它需要至少 3 档频率的 A/F 对照），也没盖住大线程数目标（28~29 个线程块与生产常见
的数百线程不是一个量级），这两条已落 §12 限制清单。

### 9.7 C 臂（启用 JFR）的开销与可得性（Stage 6 补验）

**口径**：C 臂的发起方是 JDK 自带的 `jcmd`，**不是本项目的 collector**——这是 §17.6「独立 证人」
的要求，目的是让「rc=0 但操作失败」这类形状不可能是本项目的胶水层制造的。被测负载与 A/B 同
一份 `OnlineTarget -Xmx128m`，派生量走 `stats_delta`（与 `measure-jmx-arm.sh:157` 逐字同一算法：
首末两行 STATS 之差），所以能与 §9.3 的 A 臂整窗值直接对照。驱动件 `poc/poc-13-jvm-online/jfr-arms.sh`。

| 量 | JDK 21（arm64） | JDK 8（x86_64，Rosetta） | 口径 / 判读 |
|---|---|---|---|
| 正式窗口 | 64 964 ms | 64 949 ms | 预热 20 s 丢弃；`-Xmx128m`，`heap_max` 全程 134 217 728（8 臂 123 731 968） |
| 吞吐 | **41.05 ops/s** | 35.78 ops/s | 21 臂 vs A 臂 40.48/40.40 → **+1.4 %**（方向为正，即未观察到损失）；8 臂**无同代对照**，只记绝对量 |
| CPU 时间 | **23.58 ms/s** | 47.90 ms/s | A 臂 23.81/26.87 → C 落在 A 的两 run 离散**之内**；8 臂含 Rosetta 翻译成本，不可归因给 JFR |
| 分配率 | 4.66 MB/s | 4.36 MB/s | A 臂 4.65 MB/s → +0.2 %，噪声 |
| GC | 6 次 / 20 ms | 9 次 / 39 ms | `gc_ms` 是整数毫秒且只有 6~9 个事件 ⇒ 与 §9.1 第 6 条同病，**不得算比值** |
| 末行线程数 | 10 | 11 | 与 A 臂末行 9~12 同阶 ⇒ JFR 没有留下常驻线程（与 B 臂 +4~5 完全不同） |
| jcmd 单次墙钟 | 均值 **160.7 ms**（13 条，98~383） | 均值 **343.2 ms**（13 条，246~984） | 8 臂每条贵 ≈ 2.1 倍：fork 一台新 JVM 在 Rosetta 下的启动成本，**不是 JFR 的成本** |
| dump 产物 | 360 030 B，`-rw-r--r--` | 395 864 B，`-rw-r--r--` | sha256 与头 16 字节见 `-artifacts.tsv`；权限 **0644**（对比 §9.8 的 heap dump 0600） |

四条只能从真机拿到的结论：

1. **`rc=0` 在本臂不是成功标志**（13 条里 4 条是 rc=0 的失败）：`JFR.check` 的空态
   `No available recordings.`（并附下一步提示），stop 之后 `JFR.dump` 的
   `No recordings to dump from.`（21）/ `Could not find recording "jpa-c".`（8），
   以及 21 臂 `JFR.start name=jpa-bad duration=notanumber` 回显
   `Integer parsing error nanotime value: syntax error` 却 **rc=0**（8 臂同一句是 **rc=1**，
   且带 `java.lang.IllegalArgumentException:` 前缀）。所以 `recording.rs` 的分类表
   必须先扫正文针、再看退出码，且**两臂对同一非法参数给的返回码不同**（入口 **D-170**
   钉返回码面、**D-186** 钉「空态 ≠ 失败」的投影面）。
2. **chunk 链与文件大小不是一回事**（ADR-005 §5 D3/D4 的直接实证）：21 臂产物
   `offset=0 magic=FLR0 major=2 minor=1 chunkSize=360030 absoluteChunkEnd=360030`，链上 **1 块**
   而文件内 `FLR\0` 出现 **2 次** ⇒ 扫魔数会把单块文件读成两块；8 臂产物
   `chunkSize=171866` 但文件 **395 864 B**，从 171 866 处再读**魔数缺失（链在此断开）**，
   且全文件 `FLR\0` 只出现 1 次 ⇒ 按文件大小顺序读会把 224 KB 未知字节当成第一块的尾巴。
   两臂合起来把两条铁律各自钉死：**前进只能按 `start + chunkSize`**，type id 必须按
   `(chunk, type id)` 键。
3. **`JFR.configure` 两臂都不可用，且是两个不同的原因**（入口 **D-179**）：21 臂
   `Unknown argument 'filename' in diagnostic command.`（命令在、参数不在），8 臂
   `Unknown diagnostic command`（整条命令都没有）。混成一句「configure 不支持」就会把
   「该 JDK 没有这个命令」与「该命令不认这个参数」写成同一件假事，故 `ArmTable`
   用 `configure_available` 与「参数级拒绝」两级分别记账（`recording.rs:1476`）。
4. **`default` 设置在 1 s 窗口里几乎没有采样事件**：官方 `jfr summary` 读 21 臂产物给
   `Version: 2.1 / Chunks: 1 / Duration: 1 s`，事件集中在配置与环境面
   （`jdk.NativeLibrary 1050`、`jdk.ActiveSetting 720`、`jdk.SystemProcess 581`、`jdk.Metadata 1`），
   而 `jdk.GarbageCollection`、`jdk.CPULoad`、`jdk.ThreadCPULoad`、`jdk.ExecutionSample`
   全为 **0**。⇒ 「刚 start 就 dump」拿到的是一份**看似成功但不可分析**的产物；采集侧必须
   把「录够采样周期」当成 dump 的前置条件（`policy_templates.rs` 的 duration/maxsize 校验即由此来；入口 **D-182**）。

**8 臂是「可录不可读」而不是「无 JFR」**（推翻计划 §Stage 6 字面的「8 x86_64 无 JFR」，登记 **D-169**）：
`jcmd JFR.check` 先给 `Java Flight Recorder not enabled. Use VM.unlock_commercial_features to enable.`，
解锁后 `Commercial Features now unlocked.`（rc=0），随后 `JFR.start/dump/stop` 全部成功产出 0.9 格式文件；
但该 JDK 的 `bin` 目录**没有 `jfr` 工具**（实测列表含 `jmc` 不含 `jfr`），本机无任何官方读法 ⇒ 0.9 产物的
可读性只能由本项目 `parser-jfr` 承担，POC 侧无法交叉验证。两个额外事实：同名 `name=jpa-c` 在 21 上
也能二次 `JFR.start`（得到 recording 2），8 上第二次得到 **recording 3**（编号跳过被停用的 2）⇒
「按名字唯一」不成立（D-183）；`JFR.stop` 连发两次两臂都回显 `Stopped recording "jpa-c".` 且 rc=0
⇒ 幂等性不能靠回显文案判，只能靠 `JFR.check` 的空态判。

### 9.8 G 臂（执行 Heap Dump）的四段实证（Stage 6 补验）

**口径**：与 §9.6 同——G 臂没有「不 dump」的对照组，给的是**单次诊断操作的绝对代价**，
不得换算成「相对 B 臂 +X %」。夹具 `OnlineTarget -Xmx128m`（与 A/B/C 同源），21 臂 pid 21 190、
8 臂 pid 21 618（C 臂则是 20 993 / 21 326——每臂一台新 JVM）。

| 操作 | JDK 21 墙钟 / 回显 | JDK 8 墙钟 / 回显 | 判读 |
|---|---|---|---|
| 首次 dump（成功） | **219 ms**，`Heap dump file created [4205500 bytes in 0.009 secs]` | **493 ms**，裸 `Heap dump file created` | 21 自报 9 ms 而墙钟 219 ms ⇒ 差值是 jcmd 启动 + attach + 进安全点，**不得把 0.009 s 当成目标停顿** |
| 目标已存在（未带 `-overwrite`） | 106 ms，rc=0，`Unable to create <p>: File exists` | 253 ms，rc=0，裸 `File exists` | **两臂都 rc=0**；21 的拒绝原因在回显**第二行**（D-175） |
| `-overwrite` | 115 ms，成功 `[4206297 bytes in 0.007 secs]` | **238 ms，rc=1** `Unknown argument '$HOME/Documents' in diagnostic command.` | 8u202 不认 `-overwrite`（D-177），且它**把整段路径当参数名回显** ⇒ 日志含用户名绝对路径，脱敏是硬要求（PD-48 族） |
| `-all` | 113 ms，成功 `[5081685 bytes in 0.006 secs]` | 264 ms，成功（无字节数） | 21 体积 ×1.208，8 的登记体积 7 970 229 vs 默认 1 611 943 ⇒ **×4.945**。同一开关在两臂放大约 4 倍差 ⇒ 体积只能按上界估，不能按固定倍数估 |
| `-gz=1` | 130 ms，成功 `[1374641 bytes in 0.038 secs]` | **241 ms，rc=1**（同上 Unknown argument） | 21 产物头 `1f8b0810…` = **gzip**，而扩展名仍是 `.hprof` ⇒ `parser-hprof` 直接打开必失败 |
| 缺 filename | 106 ms，**rc=1** `The argument 'filename' is mandatory.` | 259 ms，**rc=1** 同句 | 两臂唯一形状一致的负面用例 |
| 目录不存在 | 93 ms，rc=0，`Unable to create <p>: No such file or directory` | 243 ms，rc=0，裸 `No such file or directory` | 与 File exists 同族（rc=0 失败），但**是另一件事**：可行动建议不同 |
| 8 次合计 | 988 ms（均值 123.5） | 2 258 ms（均值 282.2） | 其中失败轮仍花费 93~106 / 243~267 ms ⇒ 「失败了所以免费」是错的 |

登记面（`-artifacts.tsv`，产物本体不进 git，R-70）：

| 产物 | 21 size / mode / head16 | 8 size / mode / head16 |
|---|---|---|
| `hprof` | 4 206 297 / `-rw-------` / `4a4156412050524f46494c4520312e30` | 1 611 943 / `-rw-------` / 同上**逐字相同** |
| `hprof-all` | 5 081 685 / `-rw-------` / 同上 | 7 970 229 / `-rw-------` / 同上 |
| `hprof-gz` | 1 374 641 / `-rw-------` / `1f8b08100000000004004850524f4620` | **ABSENT**（该臂未产出） |

1. **权限 0600 是应当，不是巧合**（D-178）：两臂三份 hprof 全 `-rw-------`，而 C 臂的 JFR 产物是 `-rw-r--r--`。
   ⇒ 登记段必须**实测**权限，不能沿用 JFR 的结论；`DumpModePolicy::is_acceptable` 只放行 OwnerOnly。
2. **头 16 字节判不出代际**（D-176）：两臂 head16 都是 `JAVA PROFILE 1.0`，第 19~20 字节才是
   `2e32`（1.0.2，21 臂）与 `2e31`（1.0.1，8 臂）⇒ 取证脚本首版只取 16 字节，`heap_dump.rs` 因此把
   `HPROF_HEAD_BYTES` 定为 **32**，并把「读得不够长」与「内容不符」拆成两条不同的披露。
3. **`-all` 必须进登记**（D-174）：`register()` 按**实际送出的语句 token** 判 `included_garbage`，
   而不是按请求标志——请求写了 `-all` 而被臂表丢弃时，登记成「含不可达对象」会让下游支配树把
   垃圾算进 retained size。

**四段缺一即拒在代码里是可判的**，不是文档措辞：`heap_dump.rs` 50 条用例分五档（授权 7 / 资源评估 9 /
执行 15 / 登记 14 / 四段顺序与端到端 5），其中 `execute_refuses_an_unadmitted_assessment_and_sends_nothing`
断言的是**发包数为 0**（未过评估就不许把一个字节送到目标），`missing_segments` 按「授权→评估→执行→登记」
顺序返回缺口名。授权段本身只消费 `domain::diagnostic::AuthorizationRef` 并做**一致性校验**（本地只加严），
因为架构守护 `collectors_do_not_reach_the_downstream_layers` 禁止 collector 依赖 `jpa-security`（**D-173** 裁定）。

按 §17.6 的禁令，本节写到「一次 Heap Dump 在本机两台 JVM 上分别花费 219 ms / 493 ms 墙钟、
产出 4.2 MB / 1.6 MB 文件」为止。**不得**由此得到「Heap Dump 开销可接受」：本臂堆上限只有 128 MB，
生产级 8~32 GB 堆的停顿与写盘量完全不在同一量级，且**没有扫过堆大小-代价曲线**（落 §12 第 13 条）。

### 9.9 E 臂（动态方法追踪）的安全实验与开销画像（Stage 7 补验）

**口径**：测量件是 `poc/poc-14-diag-safety/`（poc workspace 第 15 个 crate），夹具
`poc-14-diag-safety/java/TraceTarget.java` 用**同一份源**编两遍——`-g` 与 `-g:none`，
于是 E1 与 E2 的唯一差异就是「有没有 LineNumberTable」（产物字节数是这一差异的实物证据：
21 臂 **2 049 vs 1 497 B**，8 臂 **1 925 vs 1 373 B**）。计时口径与 §9.4 同源：目标自报
`innerNs`（`System.nanoTime()` 夹住 100 000 次 `work(I)J` 调用）+ `/usr/bin/time -l` 的
墙钟与 `ru_maxrss`，每臂重复取**中位数**（21 臂 reps=7、8 臂 reps=5）而不是单跑。

#### 9.9.1 §17.5 八项安全实验中的 E 臂三项（E1/E2/E3）

| 实验 | JDK 21（arm64） | JDK 8（x86_64 under Rosetta 2） | 判读 |
|---|---|---|---|
| **E1 预装载 `-agentpath`** | 18 条判据全成立；`HELLO=(协议 1.0, caps=0x0003, ring=65 536)`、`tracked=1 pending=0 unsupported=0`、`batch_frames=2 records=24`、`enter=12 exit=12 exception=0`、`distinct_method_ids={1}`、`thread_id=2`、`flags={0}`、`depth={0}`、`BYE=2（目标退出）` | 同 **18 条全成立**，仅 `thread_id=4`、`frames=(2,0,0)`、`discard=None` | 24 条记录 = 2 × 12 次调用，**逐条对账成立**（`zero_loss_ledger_reconciles`）。8 臂一帧 DISCARD 都没发是**合法的**——C 侧只在 `dropped>0 ∥ staged>0` 且距上次 ≥200 ms 才发，判据因此写成「收到就必须为零」而不是「必须收到」（**D-219**） |
| **E2 无 `-g` 类** | 7 条全成立：`unsupported=1 tracked=0 pending=0`、`batch_frames=0 records=0` | 同 7 条全成立 | 「拿不到行号」必须落成 **UNSUPPORTED + 零记录**，不得用 JFR 采样或字节码偏移**冒充**方法事件（D-108 的禁令由这条判据承担）。`declares_absent_line_numbers` 同时要求 stderr 里有 `phase=` 收尾账行，即「定论」与「静默失败」可区分 |
| **E3 运行中动态装载** | `jcmd rc=0`，回显 `return code: 98`；`accepted=false`、无 HELLO、`records=0`；**目标 JVM `java_rc=0` 存活** | `jcmd rc=1`，回显 `Unknown diagnostic command`（该诊断命令 JDK 9+ 才有，**D-218**）；同样 `accepted=false`、目标存活 | 98 = `JVMTI_ERROR_UNSUPPORTED_MODIFICATION`：`can_generate_method_entry_events` 在 `Agent_OnLoad` 返 0、在 `Agent_OnAttach` 返 98（**D-210**）⇒ **动态装载做不了方法事件**是 JVM 侧事实，`accepted=false` 是正确结论而不是缺陷。装载结果唯一的同步出口是 `Agent_OnAttach` 返回码（它变成 Attach 应答的 `ERR <reason>`），不新造入站帧类别（**D-195**） |

#### 9.9.2 开销三臂（同 JVM、同负载、同参数，只差 agent）

| 臂 | 中位墙钟 | 计时区 100 000 次调用 | 折算 | 中位 maxrss | 同窗忙等循环调用数（400 ms） |
|---|---|---|---|---|---|
| 基线（无 agent） | 21：**450 ms** / 8：**680 ms** | 21：**0.476 ms** / 8：**9.069 ms** | 4.8 / 90.7 ns·call⁻¹ | 45.02 / 29.57 MiB | 21：18 885 415 / 8：6 362 840 |
| 装载 + 事件开启，**探针未命中** | 670 / 990（**+220 / +310**） | 66.333 / 221.603（**+65.9 / +212.5**） | 663 / 2 216 ns·call⁻¹ | 46.31 / 30.06（+1.29 / +0.49 MiB） | 526 206 / 155 714 |
| 装载 + 事件开启，**探针命中** | 670 / 1 090（**+220 / +410**） | 79.636 / 261.578（**+79.2 / +252.5**） | 796 / 2 616 ns·call⁻¹ | 46.38 / 30.07（+1.36 / +0.50 MiB） | 557 637 / 163 288 |

**命中臂相对未命中臂的净增**：21 **+13.30 ms** / 8 **+39.98 ms**（每万次调用 +1.33 / +4.00 ms）。
该差值只落在计时区的 100 000 次调用上（预热轮在两臂同等存在，故被对消），
每次调用产生 enter+exit 两条事件 ⇒ **≈ 66.5 ns/事件（21）、≈ 200 ns/事件（8，含 Rosetta 折算）**。

1. **最贵的不是探针，是「事件开着」本身**：探针从未命中的臂（`tracked=0`）已经把
   计时区放大了 **139 倍（21）/ 24 倍（8）**，而命中臂只在此之上再加 20 %。原因是
   `SetEventNotificationMode` 是**全 JVM 粒度**——未命中的方法照样发事件、照样进回调，
   而且事件开启会抑制 JIT 的内联与部分优化。**最硬的证据是那段与探针毫无关系的
   纯算术忙等循环**（`tick(int)`，不在探针集合内）：同一 400 ms 窗口里的调用次数从
   1 890 万掉到 53 万（21，**×35.9**）、从 636 万掉到 15.6 万（8，**×40.9**）。
   ⇒ 结论写死：**方法级事件追踪只能短时定点使用，绝不可作为常驻采集**（落 §12、`P7-诊断开销画像.md`）。
2. **零丢弃有对账，不是「没报错」**：命中臂 12 个样本（7+5）**全部** `records=250 000` =
   2 × (100 000 + 25 000 预热)，且 `dropped=0 overflow=0`、`probes_active=1`、`caps=0x0003`、
   `ring_used=23`。环形缓冲 65 536 条在此负载下远未触顶，所以「零丢弃」证明的是
   **协议与台账自洽**，不证明 65 536 足够大（真实负载的触顶行为由 fuzz 第 7 目标与
   `budget.rs` 的丢弃计数承担，不由本臂冒充）。
3. **单跑不可信，中位数才有资格进结论**：21 命中臂的 7 个样本是
   `[92.6, 79.6, 70.9, 69.9, 70.8, 88.9, 120.1] ms`——最大/最小差 1.72 倍。首版判据写的是
   `max ≤ 2×min`，被一次机噪判红；换成的 `median_supported_by_majority`（过半样本落在
   中位数的 ±50 % 内）**测的是「中位数代表不了这组数（双峰）」而不是「跑飞了一次」**。
   换形理由与被判红的原始序列一并入档，避免读成「改到能过为止」（**PD-65**、**D-215**）。
4. **预热不是礼貌**：首版没有预热，100 000 次调用的 `work()` 在**计时区内**才触发
   OSR/C2 编译，基线臂出现量级差（`[52.8, 14.7, 16.1] ms`）。计时前先跑 `calls/4` 次
   预热，并把 `warmCalls=` 加进自报行与 `selfreport_matches_calls` 判据——**加完第一次
   三臂仍全红**（`warmCalls=[0,0,0]`），因为 `timed_run` 自建 Command 漏传了第三个参数，
   是判据当场抓住了实现（**D-220**）。
5. **修前的目标 JVM 崩溃（D-211）**：首版 `do_stop` 在 VM 退出路径上 `pthread_join`
   自己的 reader/flusher 线程，而 reader 尾部在 `g_stop_state` 时 `pthread_detach(pthread_self())`
   —— **detach 与 join 竞态**，在 JDK 8（x86_64 under Rosetta 2）**四次复现**目标 JVM
   `SIGSEGV`：`_pthread_join+0x180` ← `do_stop+0x229` ← `JvmtiExport::post_vm_death()`。
   这正是 Test Plan「装载失败可恢复且**目标 JVM 存活**」那条判据抓到的最严重形状。
   修复是**去 join 化**（线程自己 detach + 创建方存活计数 + 500 ms 有界等待，超时也继续退出），
   修后两臂 stderr 均见 `stop_wait_us=2000 threads_live=0 caller_is_reader=0`，
   仓库根 `hs_err_pid*.log` 归零，E 臂两侧各 48 条判据零未成立。

按 §17.6 的禁令，本节到此为止：**不得**由「本机 100 000 次调用 +13 ms」推出
「动态方法追踪适合生产环境」。本臂是**单线程、叶子方法、无异常、无继承**的夹具，
真实负载的方法密度、线程数与异常路径至少差一个量级，且忙等循环 ×36 的吞吐塌陷
已经说明代价取决于**全 JVM 方法调用密度**而不是探针方法自身。

## 10. 正确性验证

### 10.1 B 臂的采集侧事实（Stage 4）

开销数字只有在采集本身正确时才有意义，所以先把 B 臂的采集侧事实钉住
（`POC-14-B-arm-run{1,2}-monitor.json`，两次运行结构完全一致）：

| 核对项 | 期望 | 实测 | 结果 |
|---|---|---|---|
| 累计台账 vs 实际收到 | `ledger_points == polled_points` | 331 == 331 | PASS：poll 出去的点一条不落进台账（无「静默吞点」） |
| 丢弃与披露一致 | `dropped_points` 等于丢弃汇总里的点数 | 4 == 「主动丢弃：点 4 / 事件 0 / 帧 0」 | PASS |
| 背压可见 | 被挡下的组各自留一条 reason | 4 条 `group:*#backpressure`，且在途上限 4 与 §8.2 一致 | PASS |
| 九族齐全 | `missing_families == []` | `[]`；ClassLoading 15 / Compilation 5 / GC 64 / Memory 40 / MemoryPool 80 / OperatingSystem 45 / Runtime 5 / Threading 32 / BufferPool 45 = **331** | PASS |
| 通配展开保留实例维度 | 通配族 instances > 1 | MemoryPool 8、GC 3、BufferPool 3 | PASS |
| 语义分布求和 == 总点数 | Σ semantic == 331 | MEMORY_USAGE 88 + CUSTOM 95 + GC_DURATION 32 + THREAD_COUNT 32 + CPU_UTILIZATION 27 + GC_COUNT 24 + HEAP_USAGE 24 + CPU_TIME 9 = **331** | PASS |
| `CUSTOM` 占比 | 只能是「§3.1 三条出路」里的无对应语义项 | 95/331 = 28.7 %，全部带 `custom_semantic` tag（`crates/collector-jmx/src/metrics.rs` 模块头） | PASS（但这条比例本身值得盯，见 §13 第 4 条） |
| 属性级不可得可区分 | 坏值 ≠ 不支持 | 4 条 `LastGcInfo#{duration,startTime}: INVALID_VALUE`（第一次该类型 GC 未发生 → 桥回 absent+null） | PASS |
| 桥自报部分成功 | `collected/missing` 可见 | 1 条 `bridge-partial: collected=7 missing=2` | PASS |
| 进程不泄漏 | 桥残留 0 | 4/4 次为 0 | PASS |
| 退出码 | 0 | B 臂 2/2 rc=0；宿主侧 2/2 rc=0 | PASS |

**本臂没有产生新的代码缺陷**——但产生了 3 个**测量件**缺陷，它们同样是真问题：
① `$!` 拿到的是 `/usr/bin/time` 包装进程 pid 而不是 JVM pid（改由目标自报 `SELF pid=`）；
② 目标侧 `alloc_bytes` 收尾自报出现**负增量**（原实现对活线程求 `getThreadAllocatedBytes` 之和，
而收尾时工作线程已死 → 改成逐线程累增量）；
③ `getrusage` 的 maxrss 是「最大值」不是「合计」，直接引用会误算多进程足迹。
三者都只在真 JVM + 真进程树 + 真 macOS 上暴露，CI 的 151 条用例一条也测不到。

### 10.2 C/G 两臂的正确性面（Stage 6 补验）

| 核对项 | 期望 | 实测 / 钉住它的用例 | 结果 |
|---|---|---|---|
| rc=0 的失败能被分类 | 4 条 rc=0 失败全部不记成成功 | 两臂共 8 条 rc=0 失败正文入 `command.rs` 针表（22 条用例，含 3 条真子进程） | PASS |
| chunk 前进不靠魔数 | `absoluteChunkEnd = start + chunkSize` | `the_chain_advances_by_chunk_size_and_not_by_file_length`（8 臂 171 866 vs 395 864） | PASS |
| 魔数只用于诊断 | 扫到次数 ≠ 链上块数时不得前进 | 21 臂 `FLR\0` 2 次 / 链上 1 块（`the_recorded_21_arm_header_...`） | PASS |
| type id 按 `(chunk, id)` 键 | 不同 chunk 的同 id 不合并 | `type_ids_are_keyed_by_chunk_and_id` | PASS |
| `JFR.configure` 的两级拒绝 | 命令级 ≠ 参数级 | `ArmTable::configure_available` + 两臂原文用例 | PASS |
| 四段缺一即拒 | 未过评估**零发包** | `execute_refuses_an_unadmitted_assessment_and_sends_nothing`（断言 `transport().calls().is_empty()`） | PASS |
| 登记值以 stat 为准 | 21 EchoAndStat / 8 StatOnly / 冲突披露差值 | 段 4 共 14 条用例（含 Conflicted 差 797 B 的真例子） | PASS |
| head16 不足不得冒充可读 | 16 字节判不出代际且说清原因 | `sixteen_head_bytes_cannot_tell_the_two_generations_apart` | PASS（修前 5 条同红 → **PD-59**） |
| 原始产物不进 git | `git ls-files poc \| grep -cE '\.(hprof\|jfr)$'` = **0** | 入库的只有 sha256 + size + mode + head16（R-70）；仓内现存 62 件 `.jfr`/`.hprof` 全属 `tests/fixtures/` 与 `fuzz/corpus/` 的合成夹具，**不含在线采集产物** | PASS |
| 收尸不留目标进程 | 两台目标均退出 | `jfr-arms.sh` 的轮询收尸段（修前用 `sleep 1` 一次就判失败） | PASS（→ **PD-60**） |

### 10.3 E 臂与 §17.5 八项的安全面（Stage 7 补验）

Stage 7 交了两层证据，它们回答的是两个不同的问题，不得拿前者冒充后者（§17.5 本身
要的是「实验」，不是「用例绿」）：

| 层级 | 载体 | 数量 | 它能证明什么 | 它不能证明什么 |
|---|---|---|---|---|
| 代码级端到端 | `crates/diagnostics/tests/safety_experiments.rs` | **9**（`exp1`~`exp8` 一项一个 + 1 条自锚用例） | 一次调用从头走到尾，「闸门 → 幂等台账 → `jpa-task` 投递 → 探针台账 → 事件通道」**五段都接上了** | 真 JVM 行为（装载器与控制器是本文件里的假件） |
| 真 JVM | `poc/poc-14-diag-safety/` E1/E2/E3 + cost 三臂 | 两侧各 **48 条判据**（18+7+5+5+6+7），零未成立 | 协议对账、不支持态不冒充、装载失败目标存活、真实开销 | 其余五项实验（未授权/超预算/取消/超时/磁盘）在真 JVM 上的形状 |

| 核对项 | 期望 | 实测 / 钉住它的用例 | 结果 |
|---|---|---|---|
| 八项实验逐项有名字对得上 | `SECURITY_EXPERIMENTS: [(&str,&str); 8]` 的每个 `fn` 真存在 | `the_eight_experiment_labels_are_all_pinned_by_a_real_test` 拿**本文件源码文本**逐条 grep（Rust 运行时无法枚举 `#[test]` 名 ⇒ **D-202**） | PASS |
| 未授权不得先发包 | 闸门不过时提交数 **0** | `exp1_…_before_anything_is_submitted` 断言 `loader.calls() == 0` | PASS |
| 取消不得谎称「已停」 | 信号与确认分开披露 | `exp3_user_cancel_signals_without_claiming_already_stopped` | PASS |
| 断连是单向的 | 不得把断连当成本方主动停 | `exp5_connection_loss_is_unilateral_and_disclosed` | PASS |
| 失败恢复只对活目标 | 目标已死时不得再发恢复指令 | `exp8_failed_load_recovers_only_against_a_live_target` | PASS |
| 两侧线格式同源 | 帧头/记录/HELLO/DISCARD/BYE/CANCEL_ACK 逐字节对账 | `crates/diagnostics/tests/agent_protocol.rs`（**8** 条，含 5 组故意写反的判红反证；**D-196**） | PASS |
| 装载失败可恢复且目标存活 | E3 的 `java_rc=Some(0)` 且 `killed=false` | 两臂均成立（**D-211 修前不成立**：目标 JVM SIGSEGV） | PASS |
| 方法事件不得被采样数据冒充 | E2 `records=0` 且 `unsupported=1` | 两臂 7 条判据 | PASS |
| 目标进程不泄漏 | 跑完 `pgrep -f TraceTarget` = 0 | 两侧共 **42** 台 JVM（每侧 3 台 E 臂 + 3×reps 台 cost 臂，21 取 7、 8 取 5）全部自然退出；仓库根 `hs_err_pid*.log` = **0** | PASS |
| 证据件无个人主目录路径 | 逐件 `grep -c '/Users/'` = 0 | 两个目录共 167 件文本，洗后 0 命中（洗在**写盘出口**而非依赖门禁；**D-221**） | PASS |

**本节产生了一个真缺陷与两个测量件缺陷**：真缺陷是 D-211（VM 退出路径上的
`pthread_join`/`pthread_detach` 竞态带走目标 JVM）；测量件缺陷是 D-220（无预热 ⇒ JIT/OSR
落在计时区内）与 D-215（离散度判据把一次机噪当成「数据不可信」）——三者都只在
真 JVM + 真进程树 + macOS/Rosetta 上暴露，`diagnostics` 自身的 412 条用例一条也测不到。

## 11. 资源消耗

| 主体 | 内存 | CPU | 线程 | 备注 |
|---|---|---|---|---|
| 目标 JVM（被监控） | +36.9 MB 峰值 RSS（126.1 → 161.2 MB） | +10.5 ms/s（同窗 +40.9 %，绝对 +0.011 核） | +4~5 | 全部来自目标内装载的 management agent |
| Rust 监视器 | 6.6 MB | 1.66~1.90 % 单核（0.21~0.24 % 的 8 核） | — | release 构建；`OnlineBudget` 的 4 路在途 |
| Java 桥 JVM | 69.6~69.7 MB | 未量 | 未量 | 宿主足迹的 91 % |
| 合计（一次会话） | ≈ 76 MB 宿主 + 161 MB 目标 | 监视侧 < 2 % 单核 | — | §17.3「JVM Process Memory」 |

对照 §17.2 的问题「在线诊断对目标 JVM 和宿主环境的影响」：**目标侧影响可忽略到小
（吞吐无观察到的损失，CPU 绝对量 0.011 核），但常驻 footprint 不可忽略（RSS +27.9 %、
+4~5 线程）；宿主侧影响主要是那个 68 MB 的桥 JVM。**

## 12. 已知限制

1. **七臂交了六臂**（A/B + Stage 5 的 F + Stage 6 的 C/G + Stage 7 的 E）。**D CPU Profiler 在 P7 范围外**（入口 **D-107/O6**，本机无
   async-profiler/perf、dtrace 受 SIP）——这是范围事实而非进度事实。**F 臂只有单次绝对代价，
   没有 A/F 对照**（§9.6）；**G 臂同理**（§9.8）：两者都不得读成「已量化该类诊断对吞吐的影响」。
   **C 臂有 A 臂做对照（同为 JDK 21 + OnlineTarget + `stats_delta` 同算法）**；**E 臂是三臂自对照
   （基线 / 装载未命中 / 装载命中）且两台 JDK 都跑了**（§9.9）——但它的夹具是**单线程叶子方法**，
   外推边界写在 §9.9 末段与本节第 6 条。
2. **§17.5 八项安全实验：八项都有代码级端到端用例，但只有三项有真 JVM 实验**。未授权操作拒绝、
   超预算操作拒绝、用户取消、任务超时、JVM 连接断开、磁盘空间不足、进程退出、诊断失败恢复——
   前八项在 `crates/diagnostics/tests/safety_experiments.rs` 逐项一个用例（共 **9** 条 = 八项各一 + 自锚那一条），
   真 JVM 侧由 E1/E2/E3 覆盖「失败恢复 / 进程退出 / 能力不可得」三形。
   **但那是代码级验证，不是 §17.5 要求的真 JVM 实验**；本臂不据用例绿就声称 §17.5 通过。
3. **开销对照只覆盖 JDK 21 一档**（JDK 8 走 Rosetta，测出的 CPU 差值不可归因）。
   §17 没像 §16.3 那样列出五档硬条件，但单档意味着**没有跨版本开销画像**。
   （例外：**F/C/G/E 四臂两台 JDK 都跑了**——Thread Dump 耗时、JFR 可得性、Heap Dump
   四段与方法事件开销本身就是需要跨版本比的量。其中 **E 臂是唯一一台「8 臂也有同代对照」的**
   （基线/未命中/命中三臂同为 8u202 + Rosetta），所以它的 Δ 可归因；但 **21 与 8 的绝对值仍不得直比**
   （跨架构折算）。F/G 两臂依旧只有**绝对值**，没有同代 A 臂做分母。）
4. **重复次数 2 次**：够判断「哪个量稳定」，不够给置信区间。吞吐与 GC 两项因此只能
   判「在噪声内 / 分辨率不足」，而不是给一个百分比结论。
5. **桥 JVM 的 CPU 与线程未量**：`measure-host-side.sh` 只按 RSS 相加。一次监控会话的
   完整宿主 CPU 成本 = Rust + 桥，本臂只拿到了前者的一半。
6. **单目标单会话**：没有「同时监控 N 台」的缩放曲线。§17.6 要的「开销画像」本质上是
   N 与采样频率的二维函数，本臂只是 (N=1, 默认频率) 这一个点。
7. **未测不同频率档**：只有 §8.1 默认档。高频档（例如全族 1 s）的开销完全未知，
   而 §17.2 的「高频监控」在 C~G 之外本应也是一个臂。
8. **负载是合成夹具**：4 等待 + 1 忙等 + 1 分配线程 + direct buffer，`-Xmx128m`。
   它故意没有请求路径（所以 §17.3 的 Request Latency / P50-P99 测不了），
   结论不能外推到真实应用的分配率与 GC 压力。
9. **RSS 是 macOS 驻留量**：含共享页与压缩前的记账，跨平台不可直接比；
   §21.2 的跨平台面要另行测。
10. **本表不含按需面的开销**：A/B 两臂跑的是默认配置（`thread_detail=false`），
    且 `POC-14-B-arm-run1-monitor.json` 是按需面接线（POC-13 §10.4 缺陷 12）之前
    那个二进制产出的——该 JSON 里根本没有 `thread_detail` 字段（补接线后的
    `live_smoke` 无条件写该段）。因此本臂**不能**被读成「按需面开销 = 0 实测」：
    每线程 CPU 与状态计数的代价只有 POC-13 §8.4 那两臂的部分数据（一次
    `read_thread_info` 占一轮 poll，21 臂 16 次 poll 共 151 ms），而那是一个开了
    按需目录的臂，不可与本臂的默认臂相减得差。
11. **F 臂的两条专有限制**：① 没有频率-代价曲线（至少需要 3 档 dump 频率的 A/F 对照），
    故不得从「91 ms」推「可高频用于生产」；② 夹具只有 28~29 个线程块，与生产常见的
    数百线程不是一个量级，而 Thread Dump 的代价主要随**线程数与栈深**而不是随采样频率增长。
12. **C 臂只测了 `settings=default` 一档**：`profile` 档与自定义最小集的事件面/开销均未测
    （`policy_templates.rs` 的八模板是按规范与锚点建模的，**没有一个模板有实测开销数据**）；
    而 8 臂的 JFR 可读性**完全没有验证**（该 JDK 不带 `jfr` 工具，而 `parser-jfr` 对 0.9 的
    读取能力属 P5 已交的解析面，本臂没有重测）。另外 dump 只跑了「刚 start 就 dump」
    一种时机（Duration 1 s），未测「录 N 分钟后 dump」的产物尺寸与事件齐全度。
13. **G 臂没有目标停顿的直接读数**：只有 jcmd 墙钟（219 / 493 ms）与 21 臂回显的 dump 自报
    耗时（0.006~0.038 s），两者都不是安全点停顿；`TargetImpact.estimated_duration_ms`
    因此**故意留空并披露「耗时未实测」**（入口 **D-185**），而不是拿墙钟去冒充停顿。
    堆上限只有 128 MB ⇒ 与生产级 8~32 GB 堆不在同一量级，也没有扫过堆大小-代价曲线。
14. **G 臂的授权与预算段没有被真机反证**：四段里的段 1（授权/双人审批）与段 2（超额度即拒）
    只有代码级用例，因为 `jfr-arms.sh` 走的是裸 `jcmd`，**它本来就没授权门也没预算门**；
    「未授权即拒」的真机实验到 Stage 7 **仍未做**（本臂只交代码级端到端用例 + E 臂三形，见 §12 第 2 条与第 15 条）。
15. **E 臂的四条专有限制**：① 方法是**单线程叶子方法**（`work(I)J`）、无异常路径、无继承，
    而真实负载的 enter/exit 代价随调用密度、异常与多线程竞争增长；② 探针集合只有 1 个，
    **没有「同时追 N 个方法」的曲线** ⇒ 不得把 66.5 ns/事件乘以方法数当预算，
    `diagnostics` 的探针上限与任务超时必须由实现兜住而不是由本臂外推；③ 未测
    **暂停/恢复（CTL_PAUSE/RESUME）** 与背压顶满时的丢弃代价（§9.9 第 2 条：本臂 `ring_used=23`，
    远不触 65 536 上界）；④ 预装载臂才是主形状（E1），E3 证明动态装载拿不到方法事件，
    因此**本臂不适用于回答「已运行的生产 JVM 能否并上方法追踪」**——那个答案在
    本夹具上是「不能」（98），需先重启目标。

## 13. 风险分析

| 风险 | 触发条件 | 严重度 | 缓解 |
|---|---|---|---|
| 目标 RSS 增量把已经紧张堆外的内存推过限 | 目标常驻接近容器/ulimit 上限时 attach | 高 | 把「attach 后 RSS 至少 +25 %」写进 `JPA-05-007` 生产准入的前置检查；对内存吃紧目标默认拒绝或要求显式确认 |
| 桥 JVM × N 台线性堆到 | 同时监控多目标 | 高（默认频率下 100 台 ≈ 7.6 GB） | §16 第 1~2 条：`OnlineBudget` 加宿主内存维度 + 评估单桥多目标复用 |
| 用 `getProcessCpuLoad` 当 CPU Usage | 直接展示该 gauge | 中 | 本臂已证它出现 >100 % 越界且与计数器口径反向；展示层必须走计数器或显式标质量（`bounded_ratio` 已在归一层挡 >1.0） |
| 把整窗差值当开销结论 | 报告写作 | 中 | GC Frequency 的 +9.98 % → -0.1 % 是现成反例；PoC 规程要求 counter 同窗、gauge 给样本量（§16 第 5 条） |
| 背压挡下高频组导致曲线变稀 | 在途上限 4 且慢组占满 | 中 | 本臂 4/45 次 poll 触发、4 条请求丢弃且逐组披露；starved-first 已修（POC-13 §10.1 缺陷 2） |
| `CUSTOM` 占 28.7 % | 语义表覆盖不全 | 低-中 | 值与 tag 都在，只是语义名缺；随 §7 族扩充收敛，不能让读者把它当「已语义化」 |
| 只有 5~6 次 GC 的窗口判 GC 影响 | 短窗口 PoC | 中 | 已显式判「分辨率不足」；正式开销测试需要 ≥ 30 次 GC 事件或 ≥ 10 min 窗口（`JPA-08-003` 采集开销测试的口径） |
| 把 `-all` 产物与普通 dump 当成同一条序列比较 | 报告并列展示两次 heap dump 的体积 | 高 | G 臂实测同一目标上 21 ×1.208、8 ×4.945 ⇒ 登记必须带 `included_garbage`（D-174），**跨口径不得比体积**，否则支配树/retained size 把不可达对象当泄漏 |
| 拿 `GC.heap_dump` 回显的 `0.009 secs` 当目标停顿 | 影响记录只取 JVM 自报值 | 高 | 墙钟 219 ms 与自报 9 ms 差一个量级（差值是 jcmd fork + attach + 进安全点）；`TargetImpact` 必须记「会暂停 + 可能持续多久」而不是写文件耗时（D-185） |
| 「刚 start 就 dump」的 JFR 产物当成可用录制 | 命定式诊断任务里抢 dump | 中 | 官方 `jfr summary` 给 `Duration: 1 s` 且 `jdk.GarbageCollection/CPULoad/ExecutionSample` 全为 0 ⇒ dump 前置「录够采样周期」（D-182） |
| 猜目标 JDK 支持哪个开关 | 按版本号硬编能力 | 中 | 同一句 `GC.heap_dump -overwrite` 在 21 成功、在 8 rc=1；`JFR.configure` 两臂都失败但原因不同 ⇒ 只能靠 `ArmTable` 逐臂实测记账 |
| 把方法级事件当成长时采集手段 | 拿 E 臂的 66.5 ns/事件只看到「常数很小」 | **高** | 同一颗事件开销要乘上**全 JVM 的方法调用密度**：§9.9 实测未命中臂已经把计时区放大 139 倍、与探针无关的忙等循环吞吐掉到 1/36；且事件开启会抑制 JIT 内联 ⇒ `diagnostics` 的任务必须带超时与探针集合上限（§12 第 15 条），不得开成常驻 |
| VM 退出路径上做可崩溃的线程回收 | 诊断 agent 「干净收尾」的直觉写法 | **高**（已修） | D-211：`pthread_join` 与 `pthread_detach(self)` 竞态在 8u202/Rosetta 四次复现目标 JVM SIGSEGV ⇒ agent 的退出路径只能有界等待 + 披露残差，不能 block、不能 join |

## 14. 备选方案

| 目的 | 备选 | 代价 | 是否本轮做 |
|---|---|---|---|
| 拆清目标侧 +33 MB 非堆增量 | 加一臂 `-XX:NativeMemoryTracking=summary`，attach 前后 diff | NMT 本身有 5~10 % 开销，会把 A/B 差值污染 | 否，留给 `JPA-08-003` |
| 降宿主足迹 | 单桥多目标复用（一个桥 JVM 服务 N 台） | 要改 `collector-core` §15.3 协议帧加 target 路由 + 会话隔离，且一桥故障影响 N 台 | 否，进 §16 架构建议 |
| 免装 agent 的通道 | 只走 Attach 命令面（`jcmd` 等价）取 Thread/Dump 类，指标仍走 JMX | 拿不到连续指标流；命令面输出是文本需解析 | **已做**：Stage 5 的 F 臂双通道 + Stage 6 的 C/G 臂全程只走 `jcmd`（§9.6/§9.7/§9.8） |
| 桥 JVM 常驻压缩 | 给桥固定 `-Xmx` 上限 + 串行 GC | 可能牺牲属性批量读取吞吐，需要重测本表 | 否，登记为后续实验 |
| 高频档画像 | 全族 1 s / 2 s 各一臂 | 每档 ≈ 2 × 70 s，与 §12 第 7 条同因待补 | 否 |
| 请求型延迟 | 夹具加带延迟直方图的请求循环 | 要重写夹具 | 否；E 臂已交的是**另一类持续时间**（`stop_wait_us`、jcmd 往返、装载回调次数），不是端到端请求延迟 |
| 方法级事件不走 agent | 用 JFR `ExecutionSample` / 采样型事件代替 | 采样不是精确的 enter/exit，得不了「某方法确实被执行了 N 次」的硬结论 | **已否**：E2 的 `zero_records_no_imitation` 就是把这条退路钉死（D-108 的禁令） |

## 15. 结论

**CONDITIONAL**（§22.2：满足条件后可采用）。

已成立的（有测量结果支撑）：

1. §8.1 默认频率的 JMX 监控**未造成可观察到的吞吐损失**（同窗 -1.07 %，小于 B 臂自身离散）。
2. 监控的**目标侧成本主要是常驻 footprint 而不是算力**：+4~5 线程、峰值 RSS +27.9 %、
   CPU 时间 +0.011 核。
3. **宿主侧成本 91 % 在 Java 桥子 JVM**（69.7 MB / 76.4 MB），Rust 侧只有 6.6 MB / 1.7~1.9 % 单核。
4. 采集侧在本臂负载下**语义与披露自洽**：331 点全部入台账、4 点丢弃全部披露、九族齐全、
   无进程泄漏。
5. `getProcessCpuLoad` **不能**当 CPU Usage 权威口径（与计数器口径反向 + 出现 >100 % 样本）。
6. **JFR 在 8u202 上是「可录不可读」**（D-169，推翻计划字面的「8 无 JFR」）：解锁商业特性后
   `JFR.start/dump/stop` 全部成功，但该 JDK 不带 `jfr` 工具 ⇒ 0.9 产物的可读性**没有独立证人**。
7. **chunk 链的两条铁律各有专属实证**（ADR-005 §5 D3/D4）：21 臂「链上 1 块但魔数 2 次」、
   8 臂「链上 1 块且文件比链长 224 KB」——两个方向各自能错（§9.7 第 2 条）。
8. **`default` 档在 1 s 窗口里几乎没有采样事件**（GC/CPU/采样类计数全 0）⇒ 「JFR 开着」不等于
   「JFR 有内容」（§9.7 第 4 条）。
9. **Heap Dump 的失败面比成功面宽**：8 条调用里 5 条是失败/拒绝，其中 4 条 rc=0；而**失败
   仍然花墙钟**（93~106 ms / 243~267 ms）⇒ 重试与预算都不能按「失败免费」算。
10. 两台 JVM 上的 Heap Dump 绝对代价已量：**219 ms / 493 ms 墙钟，4.2 MB / 1.6 MB 产物，
    权限均 0600**（而 JFR 产物是 0644）。
11. **方法级事件最贵的不是探针，而是「事件开着」**（§9.9 第 1 条）：探针从未命中的臂
    已经把计时区放大 **139 倍（21）/ 24 倍（8）**；与探针无关的纯算术忙等循环在同一 400 ms
    窗口里调用次数从 1 890 万（21）/ 636 万（8）掉到 53 万 / 15.6 万（**×35.9 / ×40.9**）
    ⇒ 代价取决于**全 JVM 方法调用密度**，不是探针方法自身。
12. 命中臂相对未命中臂的净增已量：**21 +13.30 ms / 8 +39.98 ms**（每 100 000 次调用），
    折算 **≈ 66.5 ns/事件（21）/ ≈ 200 ns/事件（8，含 Rosetta）**；同时 12 个样本**全部**
    `records=250 000`、`dropped=0 overflow=0` ⇒ 零丢弃有对账而不是「没报错」。
13. **动态装载做不了方法事件**是 JVM 侧事实而不是实现缺口：`can_generate_method_entry_events`
    在 `Agent_OnLoad` 返 0、在 `Agent_OnAttach` 返 **98**（D-210）⇒ `accepted=false` 是正确结论，
    且**目标 JVM 存活**（E3 两臂 `java_rc=0`）。
14. **无 `-g` 的类只能得 UNSUPPORTED 且零记录**（E2 两臂各 7 条判据）⇒ 行号信息不是
    可绕过项，而是可得性边界（D-108 的禁令由这条判据承担）。

未成立 / 未交的（因此不能升 PASS 或 PASS_WITH_LIMITATIONS）：

1. §17.2 七臂交了六臂：**只有 D CPU Profiler 在 P7 范围外**（入口 **D-107/O6**）⇒
   **没有「各诊断方式的完整开销画像」**；而已交的 F/G 两臂**没有同代 A 臂做分母**
   （C 臂有，E 臂用自己的基线臂做分母，见 §12 第 1/3 条）。
2. §17.5 八项安全实验**只有三项（E1/E2/E3）在真 JVM 上跑过**，其余五项只有
   `crates/diagnostics/tests/safety_experiments.rs` 的代码级端到端用例 ⇒ **不得读成
   「已验证在线诊断的安全性」**（也不得反向读成「安全面未交」，见 §10.3）。
3. §17.3 的 Request Latency、P50/P95/P99 两项未测（夹具无请求路径）；**文件 I/O 一项
   Stage 6 已交但只到「单次批量写」口径**（§9.1 第 11 行）——它仍不是「稳态 I/O 开销」。
4. 单档 JDK、2 次重复、(N=1, 默认频率) 一个点——不构成画像，只构成一个坐标。

按 §17.6 末句：本报告**不宣称** JMX 在线监控适合任何生产环境。它能说的是
「在本夹具、JDK 21、默认频率、单目标下，开销落在这些量级，且已知瓶颈是桥 JVM 与目标侧
management agent 的常驻 footprint」。

## 16. 架构决策建议

1. **`OnlineBudget` 需要一个「宿主内存预算」维度。** 现在它管并发、超时、丢弃，
   而本臂证明一次会话的真实成本是 **≈ 76 MB 常驻**（且 91 % 在子 JVM 里）——
   一个只限并发的预算模型挡不住「开 100 个会话把宿主吃空」。建议在 Stage 7/9 把它
   与 `JPA-05-007` 生产安全控制接起来。
2. **单桥多目标复用值得开一份 ADR。** 依据是本臂读数：桥的足迹与会话数线性相关，
   而 Rust 侧几乎免费。若走这条路，`JPA-03-002 §15.3` 的协议帧必须加 target 路由与
   会话隔离语义（当前是「一桥一目标」假设，`bridge.rs` 的监督与 `contract.rs` 的
   `CollectionSession` 都建立在这之上）。
3. **attach 会改目标进程自身**，这条要写进 `JPA-03-004`（Attach 与动态诊断）与
   `JPA-05-007` 的准入条件：目标 RSS +25 % 量级、线程 +4~5，对内存吃紧的目标必须
   默认拒绝或要求显式确认，而不是只在文档里提一句。
4. **CPU Usage 的权威口径固定为「单调计数器窗内增量 ÷ 墙钟 ÷ 逻辑核数」**，
   `getProcessCpuLoad` 只作为带质量标记的对照量。归一层已有的
   `normalizer::bounded_ratio`（>1.0 判 `INVALID_VALUE`）与该结论一致；
   建议补一条用例锁住「比率量越界不入台账」。
5. **PoC/开销类报告规程加两条硬约束**（走 `JPA-07-009`）：
   counter 必须同窗比较（否则会出现 §9.2 的 +9.98 % vs -0.1 % 假信号）；
   gauge 必须随值给样本量与 run 间离散，且**当效应量小于 run 间离散时只能写「未观察到」**。
6. **§17.5 的八项安全实验到 Stage 7 只补齐了真 JVM 侧的三项**（E1/E2/E3），其余五项仍以
   `safety_experiments.rs` 的用例代替——用例证的是代码路径，实验证的是真实进程树在
   SIGKILL、磁盘写满、断连下的行为。**本轮实测支持这条区分不是洁癖**：修前的
   `do_stop` 竞态（**D-211**）在 412 条 `diagnostics` 用例里零命中，只在真 8u202/Rosetta
   上把目标 JVM 打成 SIGSEGV。台账的 POC-14 行仍只能记 CONDITIONAL。
7. **`parser-jfr` 对 JFR 0.9 的读取面需要单独门禁。** 依据是 C 臂的 D-169：8u202 能
   成功 `JFR.start/dump/stop` 却不带 `jfr` 工具 ⇒ 本臂无法交叉验证 0.9 产物的可读性。
   因此 `collector-jfr` 可以写「能录」，但「能录下的 0.9 能被解析」必须靠 P5 已交
   解析面 + 真 0.9 样本单独证，**不能从本臂的 dump 成功推出**。
8. **`TargetImpact.estimated_duration_ms` 的口径必须定成 jcmd 墙钟（含通道成本）并显式标注。**
   G 臂证据：JVM 自报 `0.009 secs` 与 jcmd 墙钟 `219 ms` 差一个量级，而两者都不是安全点
   停顿（§12 第 13 条 / D-185）。取小值会系统性低估影响，取大值会冒充停顿——所以取墙钟
   同时把「未实测 STW」写进 `notes`，这是能做到的最诚实形状。
9. **`ArmTable` 逐臂实测是硬要求而不是优化项。** 同一句 `GC.heap_dump -overwrite` 在 21 成功、
   在 8 rc=1；`JFR.configure` 两臂都 rc=1 但原因不同（命令级 vs 参数级，D-179）；`-all` 在
   两臂的放大系数 1.208 vs 4.945。这些无法从版本号推出 ⇒ `heap_dump.rs::HeapDumpArm` 与
   `recording` 侧的能力记账必须保留「未探测」三态，**不得默认成功**。

---

### 证据清单（§22.3 逐项对应）

| §22.3 要求 | 本件证据 |
|---|---|
| 原始实验数据 | `POC-14-{A,B}-arm-run{1,2}.txt`（逐 5 s STATS 全量）、`POC-14-host-side.tsv`（146 个 RSS 样本）、**`POC-14-F-arm-{jdk21,jdk8}.txt`（F 臂逐轮三行）**、**`POC-14-C-arm-{jdk21,jdk8}-stats.txt`（C 臂逐 5 s STATS，与 A 臂同算法）**、**`POC-14-E-arm{,-jdk8}/time-cost-*.txt`（E 臂逐样本的 `/usr/bin/time -l` 全量输出，21 臂 21 份 / 8 臂 15 份）** |
| 测试日志 | `POC-14-B-arm-run{1,2}-monitor.json` + `POC-13-live-smoke.txt`；脚本运行期 stdout 归档在同目录；**F 臂完整差分日志 `POC-13-threaddump-{jdk21,jdk8}.txt`**；**C 臂逐条 jcmd 原文 + rc + 墙钟 `POC-14-C-arm-{jdk21,jdk8}.txt`（含 chunk 表探针与 `jfr summary` 输出）、G 臂 `POC-14-G-arm-{jdk21,jdk8}.txt`（含产物 head16/sha256/mode）**；**E 臂逐样本 `POC-14-E-arm{,-jdk8}/java-cost-*.err/.out`（含 agent 的 `phase=` 台账行与 `stop_wait_us=`）+ 汇总 `POC-14-E-arm{,-jdk8}/POC-14-E-arm.json`（48 条判据逐条带 evidence）** |
| Benchmark 结果 | `POC-14-B-arm.txt`（整窗表 + 同窗表 + 逐 run 派生）、`POC-14-host-side.txt`、**E 臂三臂中位表（§9.9.2，由 `POC-14-E-arm*/POC-14-E-arm.json` 的 `numbers_obtained` evidence 可直接算出）** |
| 测试样本 | `poc/poc-13-jvm-online/java/OnlineTarget.java`（夹具源）+ 编译产物 `target/poc-13-jmx-arm/{classes,target-classes}`；**F 臂夹具 `crates/collector-attach/java/com/jpa/smoke/LockTarget.java`**；**C/G 臂夹具就是 A 臂的 `OnlineTarget`（每台 JVM 新开一个进程，预热 20 s 丢弃），无额外夹具**；**E 臂夹具 `poc/poc-14-diag-safety/java/TraceTarget.java` 的两套编译产物（`classes-g` 2 049 B / `classes-nog` 1 497 B（21），1 925 / 1 373 B（8））已入 `POC-14-E-arm*/`** |
| 环境指纹 | `POC-13-env.json`（OS/架构/CPU/JDK/rustc/git/固定条件/已跑与未跑臂）；**两臂逐项能力对照另见 `docs/reports/evidence/P7-JVM-平台矩阵.md`**（计划 §Stage 6 附带补验要求的平台矩阵件，含未验证档位清单） |
| 执行脚本 | `measure-jmx-arm.sh`、`measure-host-side.sh`、`crates/collector-jmx/java/smoke.sh`、**`crates/collector-attach/java/smoke.sh`（F 臂）**、**`poc/poc-13-jvm-online/jfr-arms.sh`（C/G 臂：逐条 jcmd 记 rc/墙钟/原文 + 收尸轮询 + 全件脱敏 + chunk 表探针 + 产物登记）**、**`poc/poc-14-diag-safety/`（E 臂，`cargo run --offline --release --bin poc-14-diag-safety -- --arm all --reps N --out …`；退出码 0/1/2 = 全过/判据不成立/环境不具备）** |
| 关键代码版本 | A/B 臂：git `b594d95` + Stage 4 工作区，被测件 `crates/collector-jmx/src/{bridge,sampling,adapter,normalizer,metrics,mbeans,transport}.rs`、`java/com/jpa/bridge/JmxBridge.java`；**F 臂：Stage 5 工作区，被测件 `crates/collector-attach/src/thread_dump.rs` + `crates/collector-attach/tests/thread_dump_live.rs`（`repeated_snapshots_have_a_measurable_cost`）**；**C/G 臂：Stage 6 工作区，对照实现 `crates/collector-jfr/src/{command,recording,policy_templates,heap_dump}.rs`（167 条用例）**；**E 臂：Stage 7 工作区，被测件 `crates/agent-jvmti/src/jvmti_agent.c`（两臂分编 arm64 / x86_64）+ `crates/diagnostics/src/ingestion/receiver.rs` + `crates/diagnostics/tests/{agent_protocol,safety_experiments}.rs`（8 + 9 条）** |
