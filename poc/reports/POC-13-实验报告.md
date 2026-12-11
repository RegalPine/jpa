# POC-13 实验报告：JVM 在线采集验证 —— JMX 臂 + Discovery/Attach/Thread Dump/Capability 四臂（真 JVM 两臂 · 独立复测）

> 依据 `JPA-09-004《技术验证与 PoC 计划》.md` §16 执行，报告结构遵循 §22.1，结论分类遵循 §22.2，证据要求对应 §22.3。
> §16.4 的七态标签由 **JPA-ADR-008 §5.3 表 2** 的 `CapabilityReportLabel::resolve(state, reason)` 投影生成，
> 报告侧不另建第二套状态词（P7 入口文档 **D-106** 的落点）。
>
> **本报告覆盖 §16.2 八项能力里的五项**：§1~§16 是 **JMX** 一项（外加它必然带出的 Attach 通道），
> §17 是 **Process Discovery / Attach / Thread Dump / JVM Capability Detection** 四臂——
> 它们由一个**不 `jpa-*` 依赖的独立 crate**（`poc/poc-13-jvm-online`）重跑，理由见 §17.1。
> JFR Recording 随 §17.2 给出（臂 8 的 `jcmd help` 面），Heap Dump / CPU Profiler 仍标
> `未在本臂执行` 而不是留空 —— 留空会被读成「通过」。
>
> 本轮最重要的一件事：CI 的 151 条用例全绿也**测不出**「桥收到通配 ObjectName 时会不会
> 展开成多实例」，也测不出「八个定时组共用容量 4 的闸门时后四组会被永久饿死」。这两件事
> 只在真 JVM 上出现，且都是本臂首跑/复跑抓到的（§10.1）。

## 1. 基本信息

| 项目 | 内容 |
|---|---|
| PoC ID | POC-13 |
| 实验名称 | JVM 在线采集验证（§16.1：确认 JPA 能安全连接 JVM 并获取运行时性能数据） |
| 本轮范围 | §16.2 八项中的 **JMX**（§2~§16，含 JMX 必需的本机 Attach 通道）+ **Process Discovery / Attach / Thread Dump / JVM Capability Detection 四臂**（§17，独立实现），均为 JDK 21 与 JDK 8 两臂 |
| 规范依据 | JPA-09-004 §16.2/§16.3/§16.4/§16.5；JPA-03-002 §3.1/§7/§8/§13/§15/§16；计划 §Stage 4 |
| 执行版本 | git `b594d95`（P7 Stage 3）+ Stage 4 未提交工作区改动；被测件 `crates/collector-jmx`（7 模块 + `java/com/jpa/bridge/JmxBridge.java`） |
| 执行时间 | 2026-12-04 |
| 负责人 | 数据基础设施方向（P7 Stage 4 / WP-P7-003 / WP-P7-005 / WP-P7-007） |
| 测试规模 | `cargo test -p jpa-collector-jmx`：**144 lib + 7 integration 全绿**；`clippy --all-targets -D warnings` clean |
| 结论 | **CONDITIONAL**（§16.5 五条全 PASS；限制：JDK 版本面只覆盖 21/8 两台、八项能力只交一项，见 §12） |

## 2. 技术假设

| 编号 | 技术假设 | 验证方式 | 结果 |
|---|---|---|---|
| A1 | 一台 Rust 进程可以通过标准 JDK API 连接另一台正在运行的 JVM 并读运行时数据，且不依赖任何非公开 agent | `smoke.sh` 每臂起真目标 JVM → 桥 `HotSpotVirtualMachine.attach` → 本地 JMX connector 往返 | **成立**：两臂 `get_info` 握手 + 九族读取全部成功，桥进程零残留 |
| A2 | 单个 JDK 版本即可完成全部在线采集（计划风险表 R-Online-1） | JDK 21（arm64）与 JDK 8（x86_64，Rosetta）两臂跑**同一份桥源与同一份目标字节码** | **成立**：同一份 `JmxBridge.java` 两臂 `-Xlint:all` 均零告警编过；两臂九族全部读到点 |
| A3 | 通配 ObjectName（`type=MemoryPool,name=*`）能在桥侧展开成多实例并保留实例维度 | 真 JVM 数「不同实例数」，与 `jcmd VM.native_memory`/`-Xmx` 已知实例数对照 | **成立（修后）**：JDK 21 展开 8 个 MemoryPool / 3 个 GC / 3 个 BufferPool；JDK 8 展开 6 / 2 / 2。首跑是 **0 点**（§10.1 缺陷 1） |
| A4 | 采集失败与主动丢弃都能被披露，而不是静默降级为空结果 | 逐条核对停止产物的 `completeness.reasons` 与 `dropped` | **成立（修后）**：两臂各 14 条披露、丢弃 72；首跑曾出现「丢弃 64 而披露 0 条且完整度读成 complete」（§10.1 缺陷 3） |
| A5 | 背压闸门不会让某些采样组永久饿死 | 真 JVM 多轮采样后核对每族点数是否为 0 | **成立（修后）**：`Scheduler::plan` 改为 starved-first 公平序；首跑后四族恒 0 点（§10.1 缺陷 2） |
| A6 | 采集不破坏目标 JVM（§16.5 第 3 条） | 目标侧 `STATS` 自报（与采集侧无关）对照：A 臂不监控 vs B 臂监控 | **成立（但要看同窗数）**：吞吐同窗 -1.07 %（小于 B 臂自身 run 间离散 5.9 % ⇒ 只能读作「未观察到损失」）、分配速率 -1.39 %；代价在**常驻 footprint**而不是算力：目标峰值 RSS **+27.9 %**、线程 +4~5（详 POC-14 §9） |

## 3. 实验目标

对应 §16.1 与 §16.5 的逐条化：

1. 证明 JMX 通道在**至少两台 major 相差 13 年的 JVM** 上都能建立、读取、正常关闭。
2. 输出 §16.4 要求的逐项七态表（不是「JMX 支持」这种整体判断）。
3. 证明失败面可区分：权限不足 / 属性不存在 / 属性存在但当前无值 / 版本不支持 /
   背压丢弃 / 断线 —— 六类**不落到同一个值**。
4. 证明采集任务可停止且不泄漏进程（§16.5 第 4 条 + 计划风险表「Bridge 子进程泄漏」）。

## 4. 实验环境

来自 `poc/reports/data/POC-13-env.json`（脚本自动落盘）+ 手工补记 JDK 8 臂：

| 项目 | 值 |
|---|---|
| OS | Darwin 26.7.3（macOS，arm64 主机） |
| CPU | Apple M（8 逻辑核） |
| JDK 臂 1 | OpenJDK 21.0.13.1（Temurin，arm64）—— 目标与桥宿主同一台 |
| JDK 臂 2 | Java SE 1.8.0_202（Oracle，x86_64，经 Rosetta）—— 目标与桥宿主同一台 |
| 桥 classpath | JDK 21：`-cp classes`（`jdk.attach` 模块内置）；JDK 8：追加 `${JAVA_HOME}/lib/tools.jar` |
| Rust | `rustc 1.8x`（`rust-toolchain.toml` 钉住，MSRV 1.85）+ cargo 同 workspace `--offline` |
| git | `b594d95`（Stage 3 HEAD）+ Stage 4 工作区 |
| 目标夹具 | `poc/poc-13-jvm-online/java/OnlineTarget.java`：4 等待线程 + 1 忙等 + 1 分配线程 + direct buffer，`-Xmx128m` |

**未覆盖的版本**：§16.3 要求 Java 8 / 11 / 17 / 21 / 25 五档，本机只装了 21 与 8 两台
`javac`（`/usr/libexec/java_home -V` 全量在册，见 §12 第 1 条）。11 / 17 / 25 **未验证**，
这是本臂结论只能到 CONDITIONAL 的第一原因。

## 5. 实验数据

| 数据件 | 路径 | 说明 |
|---|---|---|
| 两臂冒烟全量日志 | `poc/reports/data/POC-13-live-smoke.txt` | `smoke.sh` 的 stdout 原样落盘（含九族点数、实例数、语义标签分布、14 条披露） |
| 环境指纹 | `poc/reports/data/POC-13-env.json` | OS / 架构 / CPU / JDK / rustc / git / 固定条件 / 已跑与未跑臂 |
| B 臂采集侧 JSON | `poc/reports/data/POC-14-B-arm-run{1,2}-monitor.json` | `live_smoke --defaults --json` 出口（§8.1 默认间隔画像） |
| A/B 目标侧自报 | `poc/reports/data/POC-14-{A,B}-arm-run{1,2}.txt` | 每 5 s 一行 `STATS`（t/ops/cpu_ms/cpu_pct/alloc_bytes/gc_count/gc_ms/heap_used/heap_max/threads） |
| 执行脚本 | `crates/collector-jmx/java/smoke.sh`、`poc/poc-13-jvm-online/measure-jmx-arm.sh` | 两臂驱动与 A/B 对照测量 |

样本形态：每臂一次「起目标 → attach → 16 轮采样 → stop → 收尸」；A/B 对照每臂 2 次重复
（§17.4「重复实验」）+ 一次 20 s 预热丢弃。

## 6. 实验方法

1. **编译**：`javac -Xlint:all -encoding UTF-8`（JDK 8 臂另加 `-cp tools.jar`）编桥与目标；
   `-encoding UTF-8` 是硬条件而非风格 —— JDK 8~17 的默认编码是平台编码（本机回 ASCII），
   不带就刷出数千条 `未编码 ASCII 字符` 告警，把真告警冲掉（登记 **D-136**）。
2. **起目标**：`java -Xmx128m OnlineTarget <millis>`，目标第一行自报
   `SELF pid=<pid> name=<pid@host>`。脚本取**这一行**的 pid 去 attach，不用 shell 的 `$!`：
   在 `/usr/bin/time -l java …` 形状下 `$!` 是包装进程的 pid（登记 **D-138**）。
3. **握手**：Rust 侧 `JmxAdapter::start` → 起桥进程 → `get_info` 回读
   `bridge_major / target_jvm_version / target_pid / target_started_at_ms`，与请求目标做
   PID + 启动时刻复核（`generation_of`）。
4. **采样**：`CollectionScope::Metrics(Vec::new())`（全族）→ 每轮 `poll` 走
   `Scheduler::plan`（starved-first）→ `read_attributes`（通配族由桥 `queryNames` 展开）→
   归一为 `MetricPoint`。
5. **停止与收尸**：`stop` 交累计台账 + 完整性 + 丢弃计数；脚本 `pgrep` 断言桥进程残留为 0。
6. **两档频率画像**：
   - 冒烟臂：200 ms 压间隔 + 抖动归零 —— 只求九族各在真 JVM 上轮一遍；
   - `--defaults` 臂：不压间隔、不关抖动（§8.1 默认 5 s/10 s 档）—— POC-14 的 B 臂口径。

## 7. 实验参数

| 参数 | 值 | 出处 |
|---|---|---|
| 采样组间隔（冒烟臂） | 全部定时组 200 ms、抖动 0 | 夹具构造，非规范值 |
| 采样组间隔（`--defaults` 臂） | JvmBasics 10 s / Cpu 5 s / Heap 5 s / MemoryPool 10 s / GC 5 s / ThreadCount 5 s / ClassLoading 10 s / BufferPool 10 s；ThreadDetail 与 Extension 按需 | JPA-03-002 §8.1，用例 `section_8_1_intervals_match_the_spec_table` 逐行钉住 |
| 在途上限（背压容量） | 4（= `OnlineBudget::DEFAULT_PARALLELISM`） | §8.2「并发请求限制」；**禁止**用 `available_parallelism()`（计划 §Stage 4 硬条件） |
| 单次请求超时 | `Timeouts::default()`（桥侧 read 10 s） | §8.4 |
| 陈旧窗口 | `DEFAULT_STALE_TTL_MILLIS = 30_000` | §13.4 未给数值，登记 **D-135** |
| 目标 JVM 参数 | `-Xmx128m`，两臂同值；预热 20 s 丢弃 | §17.4 固定条件 |
| 重复次数 | 冒烟臂每臂 1 次；A/B 对照每臂 2 次 | §17.4「重复实验」 |

## 8. 实验结果

### 8.1 §16.2 八项能力 × 本轮状态

| §16.2 能力项 | JDK 21 | JDK 8 | 依据 |
|---|---|---|---|
| JMX | **SUPPORTED** | **SUPPORTED** | 九族全部读到点（§8.2 表），两臂 rc=0 |
| Attach | **SUPPORTED** | **SUPPORTED** | 本机 Attach 通道（21 走 `jdk.attach` 模块，8 走 `tools.jar`）握手成功 |
| Process Discovery | **SUPPORTED** | **SUPPORTED** | 未在 JMX 臂执行；**§17.5 独立复测两臂均 SUPPORTED**（ps × jps 两路，自污染已排除） |
| JVM Capability Detection | **PARTIALLY_SUPPORTED** | **PARTIALLY_SUPPORTED** | 桥 `get_info` 回读版本 + 属性级 absent 判定已在；§17.2 的八项逐个探测由独立臂给出。**两行标签不同不是矛盾而是臂面不同**：本行只覆盖 JMX 臂实际动过的探测面（版本串 + 属性缺失），四臂那一份才是 §16.2 全八项，见 §17.2 尾注 |
| Thread Dump | 未在本臂执行 | 未在本臂执行 | Stage 5（双通道）；本轮只跑 `CollectionScope::Metrics`。**§17.3 用第二套计数给出 determinant=`flag -l`** |
| JFR Recording | 未在本臂执行 | 未在本臂执行 | Stage 6；**§17.2 已给 `jcmd help`/`JFR.check` 的真机形状（21 SUPPORTED / 8 UNAVAILABLE）** |
| Heap Dump | 未在本臂执行 | 未在本臂执行 | Stage 6 |
| CPU Profiler | 未在本臂执行 | 未在本臂执行 | O6/D-107：本机无 async-profiler/perf，P7 不建该 crate |

### 8.2 JMX 臂逐项七态表（§16.4 词表逐字）

标签由 `CapabilityReportLabel::resolve(state, reason)` 投影；括号里给的是投影输入，
满足「PoC 报告逐行附 state 列」这条缓解措施（ADR-008 §7 负面表）。

| # | MBean 族 / 操作 | JDK 21 | state | JDK 8 | state | 实测证据 |
|---|---|---|---|---|---|---|
| 1 | `get_info` 握手（桥版本 + 目标身份） | SUPPORTED | VERIFIED | SUPPORTED | VERIFIED | 两臂 major 分别为 21 / 8，与 `java -version` 实校一致 |
| 2 | `Runtime`（Name / VmVersion / Uptime） | SUPPORTED | OBSERVED | SUPPORTED | OBSERVED | 8 点 / 1 实例（两臂） |
| 3 | `OperatingSystem`（ProcessCpuTime / CpuLoad / 内存） | SUPPORTED | OBSERVED | SUPPORTED | OBSERVED | 两臂 40 点；CPU_TIME 8 点、CPU_UTILIZATION 24/27 点 |
| 4 | `Memory`（Heap/Non-Heap 四维） | SUPPORTED | OBSERVED | SUPPORTED | OBSERVED | 两臂 40 点；HEAP_USAGE 24 点 |
| 5 | `MemoryPool`（通配展开） | SUPPORTED | OBSERVED | SUPPORTED | OBSERVED | 21：128 点 / 8 实例；8：96 点 / 6 实例 |
| 6 | `GarbageCollector` 基础计数 | SUPPORTED | OBSERVED | SUPPORTED | OBSERVED | 21：64 点 / 3 实例；8：46 点 / 2 实例（PS Scavenge / PS MarkSweep） |
| 7 | `GarbageCollector.LastGcInfo`（复合属性） | **PARTIALLY_SUPPORTED** | INFERRED | **PARTIALLY_SUPPORTED** | INFERRED | 两臂各 4 条 `#LastGcInfo#{duration,startTime}: INVALID_VALUE`；根因是桥回 `state=absent + VALUE_IS_NULL`（第一次该类型 GC 尚未发生），归一为 INVALID_VALUE 而非 UNSUPPORTED（§10.1 缺陷 4） |
| 8 | `Threading` 线程计数 | SUPPORTED | OBSERVED | SUPPORTED | OBSERVED | 两臂 32 点 / 1 实例 |
| 9 | `ThreadDetail`（`read_thread_info`：状态计数 + 每线程 CPU） | **PARTIALLY_SUPPORTED** | OBSERVED | **PARTIALLY_SUPPORTED** | OBSERVED | 本臂实测见 §8.4：21 臂状态点 3 条 + 每线程 CPU 点 34 个，8 臂 3 条 + 30 个。判 PARTIALLY_SUPPORTED 而不是 SUPPORTED 的理由是**锁与栈未采**——`max_depth` 默认 0，`lockedMonitors` / `lockedFilters` 不进线形（整份 `CompositeData` 会顶穿单帧上限），完整线程详情归 WP-P7-009 的 thread dump 双通道臂 |
| 10 | `ClassLoading` | SUPPORTED | OBSERVED | SUPPORTED | OBSERVED | 21：24 点；8：24 点 |
| 11 | `Compilation` | SUPPORTED | OBSERVED | SUPPORTED | OBSERVED | 两臂 8 点（§8.1 未单列编译组 ⇒ 与 JvmBasics 同频 10 s） |
| 12 | `BufferPool`（direct / mapped） | SUPPORTED | OBSERVED | SUPPORTED | OBSERVED | 21：72 点 / 3 实例；8：48 点 / 2 实例（该 JVM 无 mapped 实例时**不报错**，按「无实例」披露） |
| 13 | `HotSpotDiagnostic`（VMOption / dumpHeap） | **NOT_DETECTED** | UNKNOWN | **NOT_DETECTED** | UNKNOWN | 本臂未请求该族，因此**不能**读成「这台 JVM 没有它」：`mbeans.rs` 的 `HOTSPOT_DIAGNOSTIC` 已声明（含 `dumpHeap` 的高风险操作位），实证归 Stage 6 的 Heap Dump 四段 |
| 14 | Notification 监听（`GCNotification` 等） | **UNAVAILABLE** | UNAVAILABLE(`DisabledByTarget`) | **UNAVAILABLE** | UNAVAILABLE(`DisabledByTarget`) | 桥侧十条职责里没有通知注册通道（§15.3 十条职责逐条对照，登记 **D-139**）；本轮唯一可判的「结构性做不到」项，不是「没测」 |
| 15 | 权限不足路径（受限 MBean 读取） | **PERMISSION_DENIED** 可达（未触发） | — | **PERMISSION_DENIED** 可达（未触发） | — | `error_quality()` 把 `MBeanAccessException` / `SecurityException` 映射到 `PERMISSION_DENIED`，由 `normalizer.rs` 用例逐码钉住；两臂实测均未触发（本机自连本机无权限差） |
| 16 | 通配族无匹配实例 | 不适用（本轮全部命中） | — | 不适用 | — | 空 `instances` 是合法响应：`decode_many` 返回空表 + 调用方披露「无实例」，不编造错误码 |
| 17 | 停止与回收（`stop` + Drop 兜底） | SUPPORTED | VERIFIED | SUPPORTED | VERIFIED | 两臂 `pgrep com.jpa.bridge.JmxBridge` = 0，rc=0 |

两列的分布各自独立数（能力标签列取 `resolve()` 的输入，state 列取投影结果）：
能力标签 SUPPORTED 11 项、PARTIALLY_SUPPORTED 2 项、NOT_DETECTED 1 项、UNAVAILABLE 1 项、
PERMISSION_DENIED 1 项（可达未触发，按「未实测」读）、不适用 1 项，UNSUPPORTED 0 项；
state 列 VERIFIED 2 项、OBSERVED 10 项、INFERRED 1 项、UNKNOWN 1 项、
UNAVAILABLE 1 项、`—` 2 项。首版这里写的是「PARTIALLY_SUPPORTED 3 项 / UNKNOWN 0 项」，
与上表逐行不符——分布段必须由表算出来而不是手写。


### 8.3 两臂原始结果对照（200 ms 压间隔冒烟臂）

| 量 | JDK 21 | JDK 8 |
|---|---|---|
| 轮次 / 挂表 | 16 轮 / 5 210 ms | 16 轮 / 5 691 ms |
| 累计台账点数 | 416 | 342 |
| 逐轮交回点数 | 416（与台账相等 ⇒ 无重发、无合并损失） | 342 |
| 主动丢弃点数 | 72 | 72 |
| 披露条数 | 14（含 8 个组名 + 1 条桥部分成功 + 4~5 条属性级） | 14（同形状） |
| poll 合计 / 单次最长 | 337 ms / 55 ms | 820 ms / 95 ms |
| 桥进程残留 | 0 | 0 |
| 臂退出码 | 0 | 0 |

JDK 8 臂 poll 明显更慢（Rosetta 转译 + 老连接器实现），这条**只作记录不作门禁阈值**：
§16.5 没有给轮询耗时上限，真正的开销画像归 POC-14。


### 8.4 按需面补测臂（`--thread-detail --thread-cpu`，两臂）

首跑没有这一臂：`read_thread_info` 在全仓**没有任何生产者**，`thread_state_census` 与
每线程 CPU 只能被单测直接喂 json 帧调用（缺陷 12，见 §10.4）。补接线后两臂实测：

| 量 | JDK 21 | JDK 8 |
|---|---|---|
| 轮次 / 墙钟 | 2 轮 / 5 065 ms | 2 轮 / 5 217 ms |
| poll 次数 / 合计 / 单次最长 | 16 / 151 ms / 89 ms | 16 / 281 ms / 172 ms |
| `Threading` 族点数 | 41 点 / 1 实例 | 37 点 / 1 实例 |
| 状态分布（一轮一次枚举） | RUNNABLE 1、TIMED_WAITING 1、WAITING 1 | 同左（三态各一条） |
| 每线程 CPU 点 | 34（17 线程 × {cpu,user}） | 30（15 线程 × {cpu,user}） |
| `read_thread_info` 发送次数 | 1（= Threading 组到期的轮数） | 1 |
| 累计台账 / 主动丢弃 | 89 / 4 点 | 74 / 4 点 |
| 桥进程残留 / 臂退出码 | 0 / 0 | 0 / 0 |

三条从实测才看得清的事实：

1. **每线程 CPU 在两台 JVM 上都真拿到了值**（不是 -1 洗出来的 0）：`ThreadCpuTimeSupported`
   与 `ThreadCpuTimeEnabled` 都由桥回读并原样披露，桥**没有**为了取值调
   `setThreadCpuTimeEnabled(true)`（§3.7 尾句的硬要求）。
2. **一次枚举同时产出两半**：状态计数与每线程 CPU 共用同一次 `getThreadInfo`，
   因此 41 = 4 条属性点 + 3 条状态点 + 34 条每线程点，各态合计等于枚举条数不变式成立。
3. **5 秒内 16 次 poll 只发了 1 条 `read_thread_info`**：按需面跟着 Threading 组的
   `§8.1` 间隔走，而不是每次 poll 都发（缺陷 12c 的现场反证）。

证据文件：`data/POC-13-live-smoke-thread.txt` / `.json`（21 臂）、
`data/POC-13-live-smoke-thread8.txt` / `.json`（8 臂）。复跑命令：

```bash
SMOKE_ARGS="--thread-detail --thread-cpu --defaults \
  --json poc/reports/data/POC-13-live-smoke-thread.json" \
  crates/collector-jmx/java/smoke.sh
```

## 9. 性能数据（采集侧，§8.1 默认间隔画像）

来自 `POC-14-B-arm-run1-monitor.json`（JDK 21，45 次 poll，挂表 45 482 ms）：

| 指标 | 实测 |
|---|---|
| 有效轮次 | 28 轮（其余 17 次返回 `Pending`，即该轮无组到期） |
| 累计台账点数 | 331 |
| poll 总耗时 | 238 ms / 45 次 = **5.3 ms/poll 均值** |
| 单次 poll 最长 | 50 ms（落在恰好有多个组同时到期、通配族展开的那一轮） |
| 主动丢弃 | 4 点（全部由 §8.2 背压触发，逐组披露 4 条组名） |
| 监视器自身峰值 RSS | 72 941 568 / 73 236 480 B（= 69.6 / 69.8 MiB）——注意这是 `getrusage` 的 max(parent, child)，实测恰好等于**桥 JVM 自己的峰值**，族同刻合计见 POC-14 §9.5 |
| 监视器 CPU | user 0.69 s + sys 0.07 s / 45.9 s ≈ **1.7 % 单核**（仅 Rust 侧，桥的 CPU 未量） |

与目标侧的合计开销见 `POC-14-实验报告.md` §9（那一节才是 §17.3 的口径面）。

## 10. 正确性验证

### 10.1 本臂抓到的四个真缺陷（假桥与单测都测不出来）

| # | 现象（实测） | 根因 | 修法与反证用例 |
|---|---|---|---|
| 1 | 首跑 JDK 21 只有 5 族有点，`MemoryPool` / `GarbageCollector` / `BufferPool` **恒 0 点** | 桥把通配 ObjectName 当精确名走 `getAttribute`，`isPattern()` 未展开 | 桥侧改 `queryNames` 展开 + `result.instances[]` 回带；`decode_many` + `bridge.rs` 用例；断言在 `smoke.sh` 的「族 → 点数 / 实例数」表上 |
| 2 | 同一轮里前四族有点、后四族恒 0 点，丢弃一路涨 | 到期判定与占闸门耦合在 `Scheduler::poll`，调用方按 `SamplingGroup::ALL` 固定序敲闸门，容量 4 < 到期组数 8 ⇒ 队首优先、**尾部永久饿死** | `Scheduler::plan` 把上一轮被挡的组排到本轮最前（starved-first），只换顺序不排队（§8.2 要「丢而不堆」）；用例 `a_denied_group_gets_the_next_round_instead_of_starving` |
| 3 | `dropped.points=64` 而「披露理由（0 条）」，完整度还读成 complete | 丢弃只进了总账 `session.dropped`，`result_of` 只看 `failed_units`；明细未落台账，兜底单元也没推 | 每个被挡组写 `group:{LABEL}#backpressure` 进缺口台账 + `dropped.any()` 时兜底推 `session#dropped`；用例 `a_starved_group_is_named_in_the_disclosure_not_only_counted`、`drops_and_their_disclosure_arrive_together`（集成面） |
| 4 | `...#LastGcInfo#duration: UNSUPPORTED` —— 报告把「这台 JVM 还没跑过一次 Old GC」写成「这台 JVM 不支持 GC 明细」 | `absent` 一档不分原因：桥的 `VALUE_IS_NULL`（属性在、当前无值）与 `ATTRIBUTE_NOT_FOUND`（属性不在）都落 `UNSUPPORTED` | 新增 `absent_quality(reason)`：`NULL` ⇒ `INVALID_VALUE`，其余 ⇒ `UNSUPPORTED`；用例 `a_null_value_is_not_reported_as_an_unsupported_dimension` 两条 assert 分别钉两档不互串 |

四个缺陷里 **#2 与 #3 是同一个现场的两面**（丢弃既发生又不披露），#1 是 #2 的前置条件
——通配族展不开时每组一批，占用/归还不同轴就不会暴露。这条链解释了为什么「CI 全绿」
与「真 JVM 不可用」可以同时成立。

### 10.2 §16.5 五条通过条件逐条核对

| §16.5 条件 | 判定 | 证据 |
|---|---|---|
| 在线采集不依赖单一 JDK 版本 | **PASS** | §8.3 两臂均 rc=0；同一份 Java 源两臂 `-Xlint:all` 零告警编过；实例数按 JVM 而异（8/6、3/2、3/2）被如实展开而不是硬编码 |
| 权限失败可识别 | **PASS** | `error_quality()` 的映射表把 `PERMISSION/SECURITY/UNAUTHORIZED` 单独落 `PERMISSION_DENIED`，与 `CONNECTION/NO_SUCH_MBEAN`→`CONNECTION_FAILED`、`UNSUPPORTED`→`UNSUPPORTED`、未知码→`PARSE_FAILED` 四类互不合并；用例逐码断言。注：两臂实测均未触发权限失败（本机自连），该条判据落在**映射与用例**而不是现场触发 |
| 采集失败不破坏目标 JVM | **PASS** | 目标侧 `STATS` 由 JDK 自己的 MBean 读、不走 JMX 连接：B 臂（被监控）仍跑满 `t≈65 019 ms`、`ops` 与 A 臂同量级、进程正常退 0；两臂桥进程残留 0 |
| 采集任务可停止 | **PASS** | `stop` 交累计台账与完整性；集成用例 `a_cancelled_session_leaves_nothing_behind` 钉「cancel 后 stop 报错、重复取消不报错、poll 只能是 Pending」；冒烟脚本每臂断言残留 0 |
| 采集结果保留来源和环境信息 | **PASS** | 每个点的 `Provenance` 带 `SourceKind::Jmx` + **真实 ObjectName**（不是通配模式）、`DataLocation::file("live:jmx://…")`、采集时刻、桥版本；`attributes` 带 `mbean` / `jvm_instance_id` / `semantic_type` / 实例维度（pool/name）；环境侧由 `POC-13-env.json` 落盘 |

### 10.3 与规范字面的三处口径核对

1. **§13.1 十值词表**：本臂实际产出的成因只有 5 种（VALID / INVALID_VALUE / PARSE_FAILED /
   TIMEOUT 路径未触发 / 背压走会话层），`the_ten_result_qualities_are_all_listed` 用例
   逐字断言十值在册，防止报告表头与代码词表分叉。
2. **§15.5 单对象响应形状**：加 `instances` 段是**扩展**而非改写 —— 无该段时
   `decode_many` 退化为 `decode`，既有单对象用例仍绿（登记 **D-134**）。
3. **§15.3 职责条数**：计划 §Stage 4 写的是「职责严格限 `JPA-03-002 §15.3` 九条」，实测
   该节是**十条职责 + 六条禁止**（编号到第 10 条「连接关闭」）。`read_thread_info` 不在这
   十条职责内（属性读不含接口方法调用），计划要求的「Thread 状态计数」与「每线程 CPU」
   只能由它产出——因此扩展一个操作并登记偏差 **D-137**，条数口径差异登记 **D-133**。


### 10.4 按需面补测抓到的三个缺陷（同属「假桥全绿」的一类）

首版把线程面写成了断头路，三个缺陷都是**读代码 + 读 Java 侧**查出来的，不是跑测试跑出来的：

| # | 现象 | 根因 | 修法与反证用例 |
|---|---|---|---|
| 12 | `operation::READ_THREAD_INFO` 只被交叉核对用例引用，`thread_state_census` 无调用方 | 生产链缺最后一段：`bridge` 有方法、`metrics` 有算法、`adapter` 从不叫 | 新增 `JmxBridge::thread_detail` + `metrics::thread_detail_of` + `adapter::collect_thread_detail`；用例 `the_opted_in_catalog_pushes_per_thread_points_through_the_adapter` 从 `poll` 产物断言点到得了货 |
| 12b | `plan_round` 会把 `ThreadCpuTime` / `ThreadUserTime` 当属性发 `getAttributes` | 那两个名字在 `ThreadMXBean` 上是**带 `long` 形参的方法**，属性表里只有 `ThreadCpuTimeSupported` / `ThreadCpuTimeEnabled`；发出去只会拿到 `AttributeNotFoundException` ⇒ 台账里一条永久 ABSENT | `metrics::is_method_backed` 过滤 + 用例 `thread_cpu_time_is_not_in_the_default_catalog`、`the_opted_in_...` 里的属性名反证 |
| 12c | `due_keys` 每轮无条件追加 `on_demand_keys()` | 每次 poll 都读线程面：比 §8.1 的间隔密，且绕过背压与公平序（那两样只在 `Scheduler::plan` 里算） | 改成判定谓词（Threading 键全部在册才发）；用例 `the_thread_detail_request_follows_the_threading_group` 断言「详情请求数 == Threading 到期轮数」 |

外加两处只有读 Java 侧才会发现的形状问题：`readThreadInfo` 首版整份照抄
`CompositeData`（含 `stackTrace` 与 `lockedMonitors`），上千线程时会顶穿 `maxOutputChars`
并产出一个截断的假分布；Rust 侧期望的是紧凑行 `{id,name,state,cpu_ns,user_ns}`。
线形键由 `include_str!` 用例 `the_thread_detail_wire_keys_match_the_java_writer` 钉住
（11 个写入键 + 3 个 payload 读取键），两侧不再靠注释互指。

## 11. 资源消耗

| 项 | 值 |
|---|---|
| 桥 JVM 堆 | 默认（未设 `-Xmx`， ergonomics），两臂各 1 个进程，运行期 ≤ 冒烟时长 |
| 监视器进程（Rust，release） | 峰值 RSS 69.6 / 69.8 MiB（该值等于桥的峰值，非合计）；CPU ≈ 1.7~1.9 % 单核；单实例（每目标一进程）——完整族足迹见 POC-14 §9.5 |
| 目标 JVM RSS | A 臂 132 218 880 B → B 臂 169 082 880 B（**+27.9 %**，含连接器线程与服务端缓冲，见 POC-14 §9） |
| 目标线程数 | A 臂末行 10 → B 臂末行 14（+4：JMX 本地连接器线程） |
| 磁盘 | 本报告与数据件合计 < 60 KB |

## 12. 已知限制

1. **JDK 版本面只有 2/5**：§16.3 要求 8/11/17/21/25，本机只有 21 与 8 两台可用 JDK
   （11/17/25 无 `javac`）。跨版本结论只到「跨度 13 年的两端都成立」，**不等于**中间版本成立。
2. **只有本机通道**：远程 JMX（`service:jmx:rmi://` + 认证）与容器内目标均未测；
   `select_installation` 的候选集来自本机文件系统枚举。
3. **Thread Dump / Heap Dump / JFR / Capability Discovery 四臂未跑**（§8.1），
   故 POC-13 整体仍是 CONDITIONAL，不是 PASS。
4. **权限失败未现场触发**：§16.5 第 2 条的判据退化为「映射表 + 用例」而非真环境观测
   （本机自连本机不存在跨用户权限差）。
5. **Notification 通道结构性缺失**：桥只有请求-响应模型，无服务端主动推送（D-139）。
6. **CPU Profiler 臂不做**：O6/D-107 的既有裁定，本机无 async-profiler/perf。
7. 丢弃计数的「全部组合计」口径：披露文本里的累计数是**会话级**，而组名是**本轮级**，
   两者不同轴是刻意的（轮级组名 + 会话级总数），读表时不得把 67/72 当成同一件事。

## 13. 风险分析

| 风险 | 本轮证据 | 影响 | 处置 |
|---|---|---|---|
| 通配族在别的 JVM 上展开成数百实例（如超大 CodeCache） | JDK 21 展开 8 个 MemoryPool 正常；未测极端数量 | 单响应体积与 `truncated` 截断 | 桥侧 `matched/truncated` 已回带并披露；`§8.3` 合并策略有单次属性上限校验 |
| 桥进程泄漏 | 两臂 + 每轮断言残留 0 | 长跑会堆积僵尸 | `BridgeProcess` Drop 兜底 + `smoke.sh`/`measure-jmx-arm.sh` 双处 `pgrep` 断言 + trap |
| 闸门容量配小了导致尾部组饿死（修后新风险） | starved-first 使被饿集合在两轮间交替 | 单组曲线变稀 | 逐组披露组名；`capacity()` 进披露文本；Stage 9 门禁轮跑 `--defaults` 画像 |
| JDK 8 的 `tools.jar` 缺失 | D-127 已实测到「`java_home -v 1.8` 回一台 JRE」 | 选错宿主 → 起桥失败 | 两道独立核实（文件系统 + `java -version` 实校），失败落 `EnvironmentUnavailable` 类错误并点名候选 |
| Rosetta 下 poll 耗时 95 ms 接近超时阈值 | §8.3 两臂对照 | 低配机器上更易超时 | 超时走 `§8.4` 逐请求判定 + 陈旧续展，不放宽到「等它回来」 |

## 14. 备选方案

| 方案 | 不选理由 | 若被迫启用的路径 |
|---|---|---|
| 不走桥进程，Rust 直连 JMX（自建 IIOP/RMI 客户端） | JVM 的本地 connector 只在 Java 侧有实现；Rust 重写 `javax.management.remote.jmx-rmi` 与 attach 协议属自研 JVM 协议，风险远高于 §15.5 的三个候选 | 保持现架构 |
| 用 `jcmd` / `jstat` 外部命令代替 MBean | 输出是非稳定文本格式（且 `jcmd` 会 SAFEP 点停顿），§16.5「不破坏目标 JVM」难以论证 | 已作为能力探测的**辅助**手段（Stage 5 的 Discovery），不作数据主通道 |
| 用 dynamic MBean / `MBeanServerInvoker` 反射层 | 增加一层无必要的间接，通配展开与错误分类仍要自己做 | 保持现架构 |
| Protobuf 作桥协议 | 需 protoc（O4 离线约束）；§15.5 三候选中 JSON Lines 可人工比对且已有 fuzz 护栏 | 计划 §Stage 3 的 varint 护栏已折算为 JSON 载体下的对应物（D-125） |

## 15. 结论

**CONDITIONAL**。

- §16.5 五条通过条件**全部 PASS**（逐条证据见 §10.2），七个真缺陷已在同一轮修掉并各带回
  一条会判红的反证用例（§10.1 四个现场类 + §10.4 三个断链类）。
- 上限只能是 CONDITIONAL 的原因是**覆盖面**而不是**实现**：八项能力本轮交 1 项（JMX，
  含 Attach 通道），五个 JDK 版本只跑 2 个。按 §22.2 的定义，「满足主要目标但存在限制」
  与「满足条件后可采用」中后者更贴切 —— 条件即 §12 第 1/3 条补齐。
- 本臂不需要新架构决策：`crates/collector-jmx` 的分层（transport / bridge / sampling /
  mbeans / normalizer / metrics / adapter）由计划 §Stage 1 依赖表钉住，实测未发现需要改
  边界的证据。

## 16. 架构决策建议

1. **不建第二套「能力状态」词表**：§16.4 七态一律由 `CapabilityReportLabel::resolve` 生成。
   本臂表若出现第八个标签，门禁第一步就该红（ADR-008 I2）。
2. **把「通配展开 + 实例维度」定为桥的契约而非实现细节**：本轮四个缺陷里三个源自
   「一个响应可能带 N 份快照」没进类型层。建议 `result.instances[]` 的形状在
   JPA-03-002 §15.5 里补一段（规范回写一条，登记 **D-134**）。
3. **公平序留在调度器、披露留在会话**：不在 adapter 里另写一份轮转状态；
   `plan` 是唯一同时知道「到期」与「闸门」的地方。Stage 5/6 的 attach 与 JFR 若也分组，
   复用同一形状而不是各写各的。
4. **门禁轮必须跑 `--defaults` 而不是只跑 200 ms 压间隔**：后者能验通配展开，但会把
   「背压挡下的组数」放大到失真（72 vs 4）。Stage 9 的权威轮以 JSON 出口为准。
5. **JDK 11/17/25 补臂列为 P7 收口后的第一个环境依赖工作项**：这不是代码缺口，
   装完 JDK 就能跑同一套脚本；在补齐前 §16.3 的表述不得写成「已覆盖多版本」。

## 17. P7 Stage 5 补验臂：Discovery / Attach / Thread Dump / Capability（第二套实现）

执行体是新建的独立 crate `poc/poc-13-jvm-online`（**poc workspace members 13 → 14**）。它不调
`crates/` 下任何 `jpa-*` 代码（`JPA-09-005 §4.1`「PoC 阶段不引 jpa-* Crate」），只驱动 JDK 自带的
`jcmd` / `jstack` / `jps` / `/bin/ps`，超时与计数均在 Rust 侧自做。驱动脚本
`poc/poc-13-jvm-online/run-arms.sh` 两臂 **rc=0**（四臂全部实测，目标与负面 JVM 零残留）。

### 17.1 为什么必须换一套实现

Stage 5 最关键的一条结论（`Locked ownable synchronizers` 由 **`-l`** 决定而不是由
jcmd/jstack 决定，⇒ 入口文档 **D-156** 推翻计划 §Stage 5 与 `JPA-04-007:34/:368` 的原文）
是由**产品侧自己的解析器数出来的**。而「JVM 真不输出这一段」与「我们的解析器把这一段数成 0」
产生**完全相同的数据**——拿同一套解析器再跑一次永远证伪不了自己。故本臂的计数方式刻意不同：
只数**段头行**（`Locked ownable synchronizers:`）与 **`- <0x` 行**，不建对象图、不走
`parser-thread-dump`、不做归一化。两套实现给出同一形状，结论才站得住。

### 17.2 §16.2 八项在四臂里的逐项结果（§16.4 词表逐字）

| §16.2 能力 | JDK 21 | JDK 8 | 依据（全部为本臂实测） |
|---|---|---|---|
| Process Discovery | **SUPPORTED** | **SUPPORTED** | ps × jps 两路交集 = 目标 PID，无未解释差异（§17.5） |
| Attach | **SUPPORTED** | **SUPPORTED** | `jcmd` 6 命令全往返（21：91–143 ms；8：262–307 ms）+ 负面臂可归因 |
| Thread Dump | **SUPPORTED** | **SUPPORTED** | 四组合均有输出，`-l` 两通道都出段（§17.3） |
| JVM Capability Detection | **SUPPORTED** | **SUPPORTED** | 八项逐个给标签且词表与 §16.4 逐字一致（由 `tests/selftest.rs` 对账规范原文） |
| JFR Recording | **SUPPORTED** | **UNAVAILABLE** | 21：`jcmd help` 含 `JFR.start` 且 `JFR.check` 不报未启用；8u202：`help` 有 `JFR.stop/start/dump/check` 而 `JFR.check` 回 `Java Flight Recorder not enabled.` ⇒ 复验 **D-152** |
| JMX | NOT_DETECTED | NOT_DETECTED | **刻意**：本臂不测 JMX（§8.2 的 JMX 臂才是它的证据），给 pointer 而不给猜的标签 |
| Heap Dump | NOT_DETECTED | NOT_DETECTED | 同上，Stage 6（`jmap`/`GC.heap_dump` 在册但未探） |
| CPU Profiler | NOT_DETECTED | NOT_DETECTED | O6/D-107：本机无 async-profiler/perf，P7 不建该 crate |

> **尾注（与 §8.1 的口径关系）**：本表与 §8.1 是**同一组能力名在两个臂面上的两次读数**，不是
> 对同一件事的两种结论。§8.1 答的是「JMX 那条链路自己证实了什么」（它只能回答版本与属性
> 缺失两类），本表答的是「§16.2 要求的八项在 JDK 自带工具上能不能探出来」。因此
> JVM Capability Detection 在两处分别是 PARTIALLY_SUPPORTED / SUPPORTED 属正常，而**不得**
> 把本表的 SUPPORTED 回填进 §8.1 当作 JMX 臂的结论——那是拿另一个臂的证据顶本臂的账。

### 17.3 Thread Dump 四组合签名矩阵（推翻规范原文的独立复证）

签名按 `jcmd / jcmd -l / jstack / jstack -l` 固定顺序，`1` = 该组合输出里数到段头。
目标自报 `holders=2`，`rounds=3` 取首轮代。计数与产品侧 `thread_dump.rs` 完全无关。

| 探针 | JDK 21 段头 | 持锁行 | 线程块 | 字节 | ms | JDK 8 段头 | 持锁行 | 线程块 | 字节 | ms |
|---|---|---|---|---|---|---|---|---|---|---|
| `jcmd Thread.print` | 0 | 0 | 28 | 14 569 | 215 | 0 | 0 | 29 | 8 931 | 462 |
| `jcmd Thread.print -l` | **21** | **2** | 28 | 15 597 | 140 | **19** | **2** | 29 | 9 875 | 280 |
| `jstack <pid>` | 0 | 0 | 28 | 14 562 | 123 | 0 | 0 | 29 | 8 924 | 266 |
| `jstack -l <pid>` | **21** | **2** | 28 | 15 590 | 227 | **19** | **2** | 29 | 9 868 | 290 |

- 两臂签名均为 **`0101`** ⇒ `determinant = flag -l`、`spec_claim_holds = false`。即
  规范原文「jcmd 不输出该段」不成立：不带 `-l` 时**两个工具都不输出**，带 `-l` 时**两个都输出**。
  判定表只把 `0001`（只有 `jstack -l` 输出）这一格算作规范原文成立，其余一律 false。
- 持锁行数 2 == 目标自报 `holders=2`——这是“计数方式可信”的内置对照：换一套实现仍数回同一个值。
- 采集开销旁证（与 POC-14 F 臂同一形状）：单次 Thread Dump **均值 21 臂 176 ms / 8 臂 324 ms**，
  最值 227 / 462 ms（Rosetta）。产品侧 `jcmd` 通道均值 121–176 ms 区间（不同轮），同阶。

### 17.4 归因矩阵：文本不足以定因（⇒ D-163）

四种**真值已知**的 PID 状态（真值由脚本控制变量得到），同批跑 `jcmd <pid> VM.version`，
只读文本给一个归因猜测，与真值对摊：

| 真值 | JDK 21 实测原文 | 只读文本得 | 对 | JDK 8 实测原文 | 只读文本得 | 对 | ms（21/8） |
|---|---|---|---|---|---|---|---|
| `-XX:+DisableAttachMechanism` | `The VM does not support the attach mechanism` | disabled | ✓ | 同左 | disabled | ✓ | 92 / 344 |
| PID 未分配（999999） | `state is not ready to participate in attach handshake!` | ambiguous | ✗ | `java.io.IOException: No such process` | gone | ✓ | 5629 / 186 |
| 活着的非 JVM（`/bin/sleep`） | 与上一格**同一句** | ambiguous | ✗ | `Unable to open socket file: target process not responding or HotSpot VM not loaded` | **disabled** | ✗ | 5622 / 5493 |
| 已退出的 JVM | 与上两格**同一句** | ambiguous | ✗ | `No such process` | gone | ✓ | 5623 / 217 |

合计 **JDK 21 读对 1/4，JDK 8 读对 3/4**。两个关键事实：

1. **JDK 21 把「不存在 / 非 JVM / 已退出」合成了同一句** ⇒ 仅凭文本连这三格都分不开；
   产品侧只能靠 `ps` 的存活判定定因（印证 **D-153** 的判定顺序）。
2. **JDK 8 把「活着的非 JVM」描成了 Linux 上那句「目标禁用」** ⇒ 同一句文本跨平台指向两种
   归因。这意味着**不得仅凭该句产出 `DISABLED_BY_TARGET`**（否则给用户一条「去改目标 JVM
   参数」的错建议）。本臂拿到的旗标在位事实（`ps -o args=`）是唯一能分开两者的通道。
3. 附带一个时长事实：`jcmd` 对一台**活着的非 JVM** 要跑 **≈5.5 s** 才失败（两代 JDK 同量级），
   而不是立即报错——它在等 attach 握手。产品侧 `AttachTimeouts::defaults()` 的 attach=10 s
   高于此值，不会被误读成 `TIMEOUT`；但若有人把 attach 超时调到 5 s 以下，一次本可归因的
   失败就会变成「超时」。**新建臂时该默认值不得往下调**（§17.8）。

### 17.5 Process Discovery 的两代同形坑：枚举器把自己列进了结果（⇒ D-164）

两臂均：`ps` 给 1 行（目标）、`jps -l` 给 2 行（目标 + **`jps` 自己**）：

| 臂 | jps 自列描述符 | 排除前 | 排除后 |
|---|---|---|---|
| JDK 21 | `jdk.jcmd/sun.tools.jps.Jps` | PARTIALLY_SUPPORTED（永不调零的分歧） | **SUPPORTED** |
| JDK 8 | `sun.tools.jps.Jps` | PARTIALLY_SUPPORTED | **SUPPORTED** |

两个与直觉相反的点：（a）原注释写的是「jps 会出现在 ps 快照里而不会出现在自己的输出里」，
实测方向恰好相反——**它不会出现在 ps 的 `comm` 过滤结果里**（macOS 上 `jps` 是原生启动器，
comm 末段不是 `java`），却**会出现在 `jps -l` 自己的输出里**；（b）JDK 9+ 多了模块前缀，
按路径末段匹配认不出来，必须同时按 `/` 与 `.` 切。不排除的下游后果很具体：把枚举器自己
当成「又发现一台 JVM」，轻则假目标准确率，重则把采集挂到一台随时会退的 `jps` 上。
产品侧 `collector-attach::discovery` 走的是 `ps` + `jcmd -l` + `/proc`，**不用 `jps`**，
所以本轮不受害——但一旦改用 `jps`，这条就是必改项（已写进 D-164 的影响面）。

### 17.6 本臂触发的产品侧四处修正（不是注释，是真代码）

| # | 位置 | 修正 | 起因 |
|---|---|---|---|
| 1 | `attach.rs::classify_denial_with` | 新增 `does not support the attach mechanism` 针，且排在 `com.sun.tools.attach → NotSupported` 之前 | 旧实现下，只有异常原文、没有稳定码时，真禁用的目标会被读成「换个 JDK 臂」（错建议） |
| 2 | `attach.rs::AttachDenial::NotAttachable` + `DenialEvidence` | `Unable to open socket file` 不再单独定因：有旁证且「活着无旗标」⇒ `NOT_ATTACHABLE`，「已不在」⇒ `TARGET_GONE`，无旁证才保留 Linux 口径 | §17.4 第 2 条的跨平台歧义 |
| 3 | `attach.rs::attach_with_evidence` | 会话落态与返回的 `JpaError` 同源（各算一次会让状态对了而错误仍是 `PermissionDenied`） | 修 2 引入的必然后果 |
| 4 | `AttachBridge.java::attachErrorCode` | 同 needle 补齐 + javadoc 写清「本码不是终判」 | 桥与 Rust 侧两套分拣表不得漂移 |

回写用例三条（`attach::tests`）：`measured_texts_classify_correctly_without_any_evidence`、
`out_of_band_evidence_splits_the_ambiguous_socket_file_text`、
`evidence_driven_denials_reach_the_session_and_the_error_together`——四串实测原文逐字入档，
不是转述。`cargo test -p jpa-collector-attach`：**153 lib + 7 integration 全绿**。

### 17.7 §16.5 五条通过条件对四臂的核对

| §16.5 | 本臂证据 | 结论 |
|---|---|---|
| 能发现运行中的 JVM | 两臂 ps × jps 交集命中目标 PID | PASS |
| 能连接并取到数据 | 两臂 `jcmd` 6/6 命令往返，Thread Dump 四组合均有输出 | PASS |
| 不导致目标崩溃/重启/性能明显下降 | 目标跑完三轮自然退出，`holders` 自报不变；残留进程 0 | PASS |
| 采集任务可停止不泄漏 | 矩阵跑完目标与 `sleep` 全 kill+wait；脚本出口断言残留 0 | PASS |
| 结果与基线工具一致 | 与 `jcmd -l`/`jstack -l` 同形状（段头 21/19 行），持锁行数 == 目标自报 2 | PASS |

### 17.8 复跑与限制

```bash
POC13_JDK8=/Library/Java/JavaVirtualMachines/jdk1.8.0_202.jdk/Contents/Home \
  poc/poc-13-jvm-online/run-arms.sh          # 两臂四臂；rc 0=PASS / 1=FAIL / 2=SKIPPED
POC13_JDK=… POC13_CLASSES=… POC13_OUT=… \
  cargo run --release --manifest-path poc/Cargo.toml -p poc-13-jvm-online   # 只跑一臂
cargo test --manifest-path poc/Cargo.toml -p poc-13-jvm-online             # 20 条，零 JDK 依赖
```

限制三条（不得读成已覆盖）：① 仍只有 21/8 两代 JDK，§16.3 要求的 11/17/25 未跑；
② 本臂的 `jcmd` 通道验的是「外部工具看得到什么」，不是「自研 `AttachBridge` 看得到什么」，
后者由 §8 那一份证据负责（两者同形才是双保险）；③ 能力探测里三项 NOT_DETECTED 是
「本臂不测」的 pointer，不得写进 §16.2 的整体结论。另：归因矩阵只能证本平台（macOS）的
文本形状，Linux 的 `Unable to open socket file` 语义列在 P7 入口文档 §12 的待补环清单里。

## 18. 架构决策补充（四臂臂面）

1. **attach 失败归因不得只看文本**：新增 `DenialEvidence` 作为正式入参，并在入口规范里
   把「`Unable to open socket file` 是跨平台歧义句」写为原文（⇒ D-163）。
2. **枚举器自污染是契约而非细节**：任何走 `jps` 的枚举必须排除 `*.Jps`/`*.JCmd`（按 `.`
   与 `/` 双切），并把「排除条数」作为可披露字段（⇒ D-164）。
3. **`attach` 超时默认值下调需证据**：实测 `jcmd` 对非 JVM 要 ≈5.5 s 才失败，5 s 以下的
   默认值会把可归因的失败压成 `TIMEOUT`。

## 19. P7 Stage 8 处置：三臂未实测的逐条限制（不得读成已覆盖）

计划 §Stage 8 第 4 条原文是「POC-13 的 CPU Profiler / JVMTI / ProcFs 剩余臂在本 Stage
**或** Stage 9 补齐，缺臂逐条写进报告 §限制」。本轮选择「写入限制 + 挂进 Stage 9 的
POC-18 矩阵位」，而不是当场补一个只能跑空的臂。以下四条逐条给出**未做的理由**与
**不得写成的结论**（措辞口径同 §12 与 P7 入口文档 **D-107 / O6**）。

| 缺臂 | 本机事实（当轮实测，非沿用） | 本轮实际代替证据 | 不得读成 |
|---|---|---|---|
| **CPU Profiler 臂**（async-profiler / 系统采样） | `async-profiler` 未安装（`command -v asprof` 空）；`perf` 需 root 且本机非 root；`dtrace` 受 System Integrity Protection，未授权前对目标进程不可用 | 无。本轮不拿 JMX 采样臂冒充 profiler 臂——两者采的是不同的东西（MBean 计数 vs 栈采样） | 既不得写「CPU Profiler 集成已支持」，也不得写「不支持」；只能写「**未实测**」。能力表里该项维持 `capabilities()` 空表 + `SupportGrade::Unknown`，**不是 `NotDetected`**（从没探测过，就没有「探测不到」这个事实） |
| **JVMTI 臂**（本报告的采集侧 JVMTI 通道） | 可得（JDK 21 / 8 两臂均能装载），但本报告的臂面只覆盖 JMX + Attach + Discovery + Thread Dump 四臂 | 同一件事在 **POC-14 §9.9 的 D/E 臂**已真机实测（JDK 21 与 8 两臂，含 `Agent_OnAttach` 往返、方法事件交接、`dropped=0` 台账与 §17.5 八项安全实验） | 不得在本报告里当作「已验」引§19 自己的编号；也不得在 POC-14 里当作「已覆盖 POC-13 的 JVMTI 臂」——两者验证的是不同 crate 的不同入参面（交叉引用而非互相替代） |
| **ProcFs 臂**（`/proc` 读目标 JVM 的 CPU / 内存） | **macOS 根本不提供 `/proc`**；`kernel::procres` 的 procfs 面在本平台无对象可读 | 无。本机只有 `sysctl` / `vm_stat` 路径，而它不是规范点名的 procfs 臂 | 不得写「已兼容 Linux procfs」，也不得写「procfs 不可用所以放弃」；归入 P7 入口文档 §12 的 **Linux 待补环清单**，随 Stage 9 的 POC-18 平台矩阵一并处置 |
| **OTLP SDK 互操作臂**（本轮新增面） | 仓库无网且口径 **O4** 禁止引入 `opentelemetry-proto` / tonic / hyper / axum ⇒ 无真客户端可驱 | 真实 `TcpListener` 回环往返 + 逐字节手造的 HTTP 头部（含 chunked、请求走私、obs-fold、头部过读等对抗形状）：`jpa-collector-otel` lib 97 条 + 集成对账 8 条全绿 | **不得读成「已与 OpenTelemetry SDK 互操作通过」**。本轮只能证「本层对 OTLP/HTTP 的字节形状与响应语义自洽」；官方 SDK 互操作属 P8+ 增量（⇒ D-244） |

一句话收口：本节四个格里的“本轮实际代替证据”为「无」的两行（CPU Profiler / ProcFs），
在 Stage 9 的交付物清单里必须仍写「未验证」而不是「不适用」；它们的存在本身就是本报告的
**CONDITIONAL** 结论的一部分（见 §15）。

### 附：证据文件清单（§22.3）

| 类别 | 文件 |
|---|---|
| 测试日志 | 同上（含两臂九族点数与 14 条披露原文） |
| Benchmark 结果 | `poc/reports/data/POC-14-B-arm.txt`、`POC-14-B-arm-runs.tsv`、`POC-14-B-arm-run{1,2}-monitor.json` |
| 测试样本 | `poc/poc-13-jvm-online/java/OnlineTarget.java`（两臂同一份字节码） |
| 原始实验数据 | `poc/reports/data/POC-13-live-smoke.txt`、`POC-13-live-smoke-thread.txt` / `.json`（21 臂按需面）、`POC-13-live-smoke-thread8.txt` / `.json`（8 臂）、`POC-14-{A,B}-arm-run{1,2}.txt` |
| 环境指纹 | `poc/reports/data/POC-13-env.json` |
| 执行脚本 | `poc/poc-13-jvm-online/measure-jmx-arm.sh`、`crates/collector-jmx/java/smoke.sh`、`crates/collector-jmx/examples/live_smoke.rs`；**四臂**：`poc/poc-13-jvm-online/run-arms.sh` |
| 四臂 JSON（脱敏后） | `poc/reports/data/POC-13-arms-{jdk21,jdk8}.json`（含 `denial_matrix` 四格真值对摊）、`POC-13-attach-{jdk21,jdk8}.json`、`POC-13-threaddump-{jdk21,jdk8}.txt` |
| 四臂 F 臂开销 | `poc/reports/data/POC-14-F-arm-{jdk21,jdk8}.txt`（产品侧 5 轮 × 2 通道，详 POC-14 §9.6） |
| 关键代码版本 | JMX 臂：`b594d95` + Stage 4 工作区（`crates/collector-jmx/src/{transport,bridge,sampling,mbeans,normalizer,metrics,adapter}.rs`、`crates/collector-jmx/java/com/jpa/bridge/JmxBridge.java`、`crates/collector-jmx/tests/contract_surface.rs`）；四臂：Stage 5 工作区（`crates/collector-attach/src/{discovery,identity,capabilities,attach,thread_dump,transport,testing}.rs`、`crates/collector-attach/java/com/jpa/bridge/{AttachBridge,Json}.java`、`poc/poc-13-jvm-online/src/*.rs`、`poc/poc-13-jvm-online/tests/selftest.rs`） |
