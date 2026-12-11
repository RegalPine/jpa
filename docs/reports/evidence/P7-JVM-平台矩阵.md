# P7 JVM 平台兼容性矩阵（两臂实测 + 未验证档位）

> **本件是什么**：计划 §Stage 6「附带补验」要求的「JVM 兼容性对照（21 arm64 有 JFR /
> 8 x86_64 无 JFR）落 `docs/reports/evidence/` 平台矩阵件」。
>
> **本件的关键改判**：计划给的字面前提是 **「8 x86_64 无 JFR」——实测不成立**。
> JDK 8u202 上 `JFR.start/dump/stop` 在解锁商业特性后**全部成功**并产出 395 864 字节的
> FLR 0.9 文件，只是该 JDK **不带 `jfr` 工具** ⇒ 正确结论是「**可录不可读（无证人）**」
> 而不是「无 JFR」。已登记为入口 **D-169**，本件按实测写，不按计划字面写。
>
> **判定纪律**：每一格必须能 grep 回证据文件；**未跑的一律写「未验证」，不得写「通过」**
> （同一纪律见 `JPA-P7-入口门禁判定与合规偏差.md` §9 与 POC-13/POC-14 报告）。

## 1. 两台被测 JVM

| 项 | 臂 1 | 臂 2 |
|---|---|---|
| 发行版与版本 | OpenJDK 21.0.13.1 2026-11-17 LTS（Temurin） | Java SE 1.8.0_202（Oracle） |
| 安装路径 | `/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home` | `/Library/Java/JavaVirtualMachines/jdk1.8.0_202.jdk/Contents/Home` |
| 指令集 | **arm64（原生）** | **x86_64，经 Rosetta 2 转译** |
| 宿主 | 同一台：Darwin 26.7.3（macOS）/ Apple M1 / 8 逻辑核 | 同左 |
| rustc / cargo | 1.99.1 (58cf8f9c3) / 1.99.1 (5f94df478) | 同左（Rust 侧与 JVM 臂无关） |
| 负载夹具 | `poc/poc-13-jvm-online/java/OnlineTarget.java`，`-Xmx128m`，预热 20 s 丢弃 | 同左（同一份源） |
| 证据 | `poc/reports/data/POC-14-C-arm-jdk21.txt` 等 | `poc/reports/data/POC-14-C-arm-jdk8.txt` 等 |

**跨臂可比性限制**：8 臂走 Rosetta，其 CPU 时间/墙钟与 21 臂**不可归因到「JDK 版本差异」**
（POC-14 §12 第 3 条）。因此本矩阵对 8 臂只记**绝对观测值与可得性**，不记「相对 21 臂慢 X %」
这类结论。

## 2. JFR 面（Stage 6 C 臂实测）

| # | 能力项 | JDK 21（arm64） | JDK 8u202（x86_64 Rosetta） | 证据 |
|---|---|---|---|---|
| 1 | JFR 是否需要解锁 | 不需要；`JFR.check` 直接 `No available recordings.`（rc=0） | 需要；未解锁时 `JFR.check` 回 `Java Flight Recorder not enabled.` + `Use VM.unlock_commercial_features to enable.`（**rc=0**） | `POC-14-C-arm-{jdk21,jdk8}.txt` §1 |
| 2 | `VM.unlock_commercial_features` | **rc=1 `Unknown diagnostic command`**（该命令在 21 上不存在） | rc=0 `Commercial Features now unlocked.` | 同上 |
| 3 | `JFR.start settings=default` | rc=0，回显 `Started recording 1. No limit specified, using maxsize=250MB as default.` | rc=0，回显 `Started recording 1. No limit (duration/maxsize/maxage) in use.` | 同上 |
| 4 | `JFR.configure filename=…` | **rc=1 `Unknown argument 'filename' in diagnostic command.`（参数级拒绝）** | **rc=1 `Unknown diagnostic command`（命令级拒绝）** | 同上；⇒ 入口 **D-179**：两级原因不同，只按 rc 归因会把两件不同的事混成一件 |
| 5 | 非法 `duration=notanumber` | **rc=0** + `Integer parsing error nanotime value: syntax error` | **rc=1** + `java.lang.IllegalArgumentException:` 前缀 | 同上；⇒ **D-170**：**同一类非法输入两臂返回码相反** |
| 6 | 同名重复 start | rc=0，得到 `Started recording 2.`（同名可并存） | rc=0，得到 `Started recording 3.`（**编号跳号**） | ⇒ **D-183**：`name` 不是唯一键，`stop` 回显也不足以判幂等 |
| 7 | stop 之后再 dump | rc=0 + `No available recordings.`（**rc=0 的失败**） | rc=0 + `Could not find recording "jpa-c".`（**rc=0 的失败**） | ⇒ **D-186**：空态 ≠ 失败，必须读正文 |
| 8 | 产物 chunk header 版本 | `FLR\0` major=**2** minor=**1** | `FLR\0` major=**0** minor=**9** | `-artifacts.tsv` 的 head16 + chunk 表 |
| 9 | 产物尺寸 | 360 030 B | 395 864 B | `-artifacts.tsv` 各 **1** 行（`JFR.dump` 产物）；另有 `jfr-configured` 两臂 **ABSENT** 只记在 `.txt`（因 `JFR.configure` 本就失败） |
| 10 | 产物权限 | `-rw-r--r--`（**0644**） | `-rw-r--r--`（**0644**） | 同上；⇒ **D-178**：与 heap dump 的 0600 不同，**不能假设「诊断产物默认仅属主可读」**——JFR 产物含命令行、系统属性、环境变量等敏感串 |
| 11 | chunk 链自洽性 | `chunkSize=360030 = file_size`，链上 **1** 块，但文件内 `FLR\0` 出现 **2** 次 ⇒ 魔数会多算 | `chunkSize=171866`，链上 1 块；offset 171 866 处**魔数缺失（链在此断开）**，文件 395 864 B ⇒ **224 KB 未被链解释** | chunk 表探针（`jfr-arms.sh::chunk_table`）；⇒ ADR-005 §5 D3/D4 的**两个方向的专属实证** |
| 12 | 官方 `jfr` 工具 | **有**；`jfr summary` 出 `Version: 2.1 / Chunks: 1 / Duration: 1 s` | **无**（bin 目录含 `jmc` 但不含 `jfr`） | §3 交叉验证段；⇒ **D-169** |
| 13 | `default` 档事件齐全度（1 s 窗口） | 有内容：`jdk.NativeLibrary 1050`、`jdk.ActiveSetting 720`、`jdk.SystemProcess 581`、`jdk.BooleanFlag 490`、`jdk.Checkpoint 12`、`jdk.ThreadDump 2`、`jdk.Metadata 1`、`jdk.JVMInformation 1`。**全为 0**：`jdk.GarbageCollection`、`jdk.CPULoad`、`jdk.ThreadCPULoad`、`jdk.ExecutionSample`、`jdk.ObjectAllocationInNewTLAB` | **不可判**（无工具，且 P5 解析面未在本臂重测） | 同上；⇒ **D-182**：「JFR 开着」≠「JFR 有内容」 |
| 14 | `JFR.start` 无 `filename` 的默认落点 `hotspot-pid-*.jfr` | 两臂**均未产生**该文件 | 同左 | 「默认落点残留」段 |
| 15 | jcmd 墙钟（13 条） | 合计 2 089 ms，**均值 160.7 ms**，区间 98~383 ms | 合计 4 462 ms，**均值 343.2 ms**，区间 246~984 ms | `POC-14-C-arm-{jdk21,jdk8}-calls.tsv`（3 列：statement / rc / wall_ms） |
| 16 | 对目标负载的可测影响 | 与 A 臂同算法：41.05 ops/s、23.58 ms/s CPU、4.66 MB/s 分配、6 次 GC / 20 ms —— 吞吐较 A 臂（40.48/40.40）**+1.4 %**，CPU 落在 A 臂 run 间离散内 | 35.78 ops/s、47.90 ms/s、4.36 MB/s、9 次 GC / 39 ms —— **无同代 A 臂做分母，不得换算成相对开销** | `POC-14-C-arm-{jdk21,jdk8}-stats.txt` 首末行 + `measure-jmx-arm.sh:157` 同算法 |

## 3. Heap Dump 面（Stage 6 G 臂实测）

| # | 能力项 | JDK 21 | JDK 8u202 | 证据 / 归属 |
|---|---|---|---|---|
| 1 | `GC.heap_dump <path>` | rc=0，**两行**：`Dumping heap to <p> …` + `Heap dump file created [4205500 bytes in 0.009 secs]` | rc=0，**单行**裸 `Heap dump file created`（无路径行、无字节数、无耗时） | `POC-14-G-arm-{jdk21,jdk8}.txt`；⇒ `EchoShape::TwoLineWithPathAndBytes` vs `BareCreatedOnly` 两态；8 臂尺寸只能来自 `stat`（`SizeSource::StatOnly`） |
| 2 | 已存在文件不加 `-overwrite` | **rc=0** + `Unable to create <p>: File exists`（墙钟仍 106 ms） | **rc=0** + 裸 `File exists`（墙钟仍 253 ms） | ⇒ **D-175**：21 的拒绝原因在回显**第二行**；两臂都是 **rc=0 的失败**，且**失败也花墙钟** ⇒ 重试预算不得按「失败免费」算 |
| 3 | `-overwrite` | **rc=0 成功**（`[4206297 bytes in 0.007 secs]`） | **rc=1**，且把路径当参数名回显：`Unknown argument '$HOME/Documents' in diagnostic command.` | ⇒ **D-177** |
| 4 | `-all` | rc=0，5 081 685 B（较默认 **×1.208**） | rc=0，7 970 229 B（较默认 **×4.945**） | 同上；⇒ **D-174**：登记必须带 `included_garbage`，跨口径不得比体积 |
| 5 | `-gz=1` | rc=0，1 374 641 B，头 `1f8b0810…`（真 gzip） | **rc=1 不支持**（同 `Unknown argument` 句） | ⇒ **D-177** |
| 6 | 缺 `filename` | rc=1 + `java.lang.IllegalArgumentException: The argument 'filename' is mandatory.` | rc=1 + **同一句** | 两臂唯一完全一致的一条 |
| 7 | 目录不存在 | **rc=0** + `Unable to create <p>: No such file or directory` | **rc=0** + 裸 `No such file or directory` | ⇒ **D-186**：又是 rc=0 的失败，但与 File exists **是另一件事**（可行动建议不同） |
| 8 | 产物权限 | 三份全部 `-rw-------`（**0600**） | 两份全部 `-rw-------`（**0600**） | `-artifacts.tsv` 各 3 / 2 行；⇒ **D-178**：0600 是应当而非缺陷，但**同一 JDK 的 JFR 产物是 0644** |
| 9 | HPROF 格式版本 | `JAVA PROFILE 1.0.2` | `JAVA PROFILE 1.0.1` | hexdump 第二行按 `2e32 0000 0000 0800` / `2e31 0000 0000 0800` 取证（ASCII 列只到 `JAVA PROFILE 1.0`，整串不可直接 grep）；两者 **head16 完全相同**（`head16=4a4156412050524f46494c4520312e30`，各 2 行）⇒ **D-176**：只读前 16 字节**判不出代际**，必须读满 32 字节并按 NUL 截断 |
| 10 | id size（tag size） | 8（64 位） | 8（64 位） | 头内 `0000 0008`；两臂同 |
| 11 | jcmd 墙钟（8 条） | 合计 988 ms，**均值 123.5 ms**，首条 219 ms | 合计 2 258 ms，**均值 282.2 ms**，首条 493 ms | `-calls.tsv` |
| 12 | 目标停顿（STW）直接读数 | **未实测** | **未实测** | JVM 自报 `0.009 secs` 是写文件耗时，不是安全点停顿 ⇒ `TargetImpact.estimated_duration_ms` **故意留空并披露**（**D-185**） |

## 4. 其余在线面（Stage 4 / Stage 5 已测，同两臂）

| 能力项 | JDK 21 | JDK 8u202 | 证据 |
|---|---|---|---|
| JMX 桥源码可编译性 | 同一份 `JmxBridge.java`，`javac -Xlint:all` **零告警** | 同左（走 `tools.jar` 臂） | `POC-13-实验报告.md` §2 A2 |
| 九族实时指标 | 全部读到点 | 全部读到点 | 同上 |
| Attach 归因（4 种真值已知的 PID 状态，只读文本判因） | **读对 1/4**：把「不存在 / 非 JVM / 已退出」合成同一句 | **读对 3/4** | `POC-13-实验报告.md` §17.4 ⇒ **D-163** |
| `Thread.print` 不带 `-l` 是否输出持锁段 | **不输出**（0 段头 / 0 持锁行） | **不输出** | `POC-13-threaddump-{jdk21,jdk8}.txt` |
| `Thread.print -l` | 21 段头 / 2 持锁行 / 28 线程块 / 15 597 B | 19 段头 / 2 持锁行 / 29 线程块 / 9 875 B | 同上：规范「jcmd 不输出该段」的字面说法**不成立**（`spec_claim_holds = false`） |
| Thread Dump 单次耗时（4 通道均值） | **176 ms** | **324 ms**（Rosetta） | `POC-13-实验报告.md` §17.3；POC-14 F 臂同形状 |

## 5. 未验证档位（一律记「未验证」，不得记「通过」）

| 档位 / 平台 | 本矩阵是否覆盖 | 缺口与影响 |
|---|---|---|
| JDK 11 | **未验证** | 11 是 JFR 开始免费开放的第一档，`unlock_commercial_features` 分支在此应为 no-op；未测 |
| JDK 17 | **未验证** | 计划 §16.4 的目标档之一 |
| JDK 25 | **未验证** | 最新 LTS；chunk header 是否仍为 2.x 未知 |
| JDK 8 **原生 arm64**（或 8 在高版本 macOS 无 Rosetta） | **未验证** | 本件 8 臂数据全部**混入 Rosetta 转译成本** |
| Linux x86_64 运行面 | **未验证** | `jcmd` 通道、attach socket 路径（`/tmp/.java_pidNNN`）、`procfs` 读法均与 macOS 不同；`scripts/verify-increment.sh` 的 Linux 步骤本阶段未跑 |
| Windows | **未验证** | 同上（命名管道 / 进程枚举差异） |
| 容器（PID namespace、只读 rootfs、非 root 用户） | **未验证** | Stage 5 已判「容器内 `ServiceNotRunning` 需与 `PermissionDenied` 区分」，但只在**代码级用例**里，无真容器臂 |
| `collector-otel`（OTLP/HTTP） | **未建档即未验证** | 属 Stage 8 |
| `diagnostics` / `agent-jvmti` 方法追踪 | **未验证** | 属 Stage 7；JVMTI 在 8u202 与 21 上的 `Method Entry/Exit` 开销差异完全未知 |
| `collector-profiler`（async-profiler / perf / dtrace） | **不做（P7 范围外）** | 入口 **D-107/O6**：本机无 async-profiler/perf，dtrace 受 SIP；这是范围事实而非进度事实 |

## 6. 本矩阵对代码的三条硬约束（已落到用例）

| 约束 | 落点 | 用例数 |
|---|---|---|
| chunk 前进只按 `chunkSize`，魔数只作诊断；type id 按 `(chunk, type id)` 键 | `crates/collector-jfr/src/recording.rs` | `the_chain_advances_by_chunk_size_and_not_by_file_length`、`type_ids_are_keyed_by_chunk_and_id`、`the_recorded_21_arm_header_…` |
| 能力按**臂**记账且保留「未探测」三态，不得按版本号推断、不得默认成功 | `heap_dump.rs::HeapDumpArm`（`supports_all/supports_overwrite/supports_gzip/echo_shape`）+ `ArmTable::configure_available` | 段 3 共 15 条 |
| 授权→评估→执行→登记四段缺一即拒，未过评估**零发包** | `heap_dump.rs` 四段 + `BudgetCheck` | `execute_refuses_an_unadmitted_assessment_and_sends_nothing`（断言 `transport().calls().is_empty()`） |

`cargo test -p jpa-collector-jfr --lib` = **167 passed / 0 failed**（`command.rs 22 +
policy_templates.rs 23 + recording/tests.rs 72 + heap_dump/tests.rs 50`）。

## 7. 一句话结论

**同一份诊断语句在两台 JVM 上的「能不能用、怎么失败、产物是什么口径」三件事都不一样**，
且差异**无法从版本号推出**（`-overwrite` 一臂 rc=0 一臂 rc=1；非法 duration 一臂 rc=0 一臂
rc=1；`JFR.configure` 两臂都失败但一级不同；head16 两臂相同而代际不同）⇒ P7 的采集侧必须
把「逐臂实测 + 按实际送出语句登记」当成硬性设计，而不是可选优化。

---

### 证据文件清单

| 文件 | 内容 |
|---|---|
| `poc/reports/data/POC-14-C-arm-{jdk21,jdk8}.txt` | C 臂逐条 jcmd 原文 + rc + 墙钟 + chunk 表 + `jfr summary` + bin 目录清单 |
| `poc/reports/data/POC-14-C-arm-{jdk21,jdk8}-calls.tsv` | C 臂 13 条调用（statement / rc / wall_ms 三列） |
| `poc/reports/data/POC-14-C-arm-{jdk21,jdk8}-stats.txt` | C 臂逐 5 s 目标自报 STATS（与 A 臂同算法） |
| `poc/reports/data/POC-14-G-arm-{jdk21,jdk8}.txt` | G 臂 8 条 `GC.heap_dump` 原文 + rc + 墙钟 + 产物登记 + 头 32 字节 hexdump |
| `poc/reports/data/POC-14-G-arm-{jdk21,jdk8}-artifacts.tsv` | G 臂产物（kind / size / mode / sha256 / head16） |
| `poc/poc-13-jvm-online/jfr-arms.sh` | 采集件：逐条记 rc/墙钟/原文 + 收尸轮询 + 全件脱敏 + chunk 表探针 |
| `poc/reports/POC-14-实验报告.md` | §9.7（C 臂画像）、§9.8（G 臂四段实证）、§10.2（正确性面） |
| `poc/reports/POC-13-实验报告.md` | §17.3（Thread Dump 四通道）、§17.4（Attach 归因矩阵） |
| `poc/reports/data/POC-13-env.json` | 环境指纹（OS/架构/CPU/JDK/rustc/git/固定条件）；**注意它是 Stage 4 快照**，其 `arms_pending` 列的 C/F/G 已在 Stage 5/6 补跑，以 POC-14 §8.1 为准 |

**入库纪律（R-70）**：`git ls-files poc | grep -cE '\.(hprof|jfr)$'` = **0** ——原始诊断产物
**一律不入库**，入库的只有 sha256 + size + mode + head16/head32。仓内现存 `.jfr`/`.hprof`
文件全部属 `tests/fixtures/` 与 `fuzz/corpus/` 的合成夹具，不含在线采集产物。
