# POC-02 实验报告：JVM 运行环境识别验证

> 依据 `JPA-09-004《技术验证与 PoC 计划》.md` §5 执行，报告结构遵循 §22.1，结论分类遵循 §22.2。
> 本报告所有数字均为本机真实运行的采集结果，可用 `cargo run --release --manifest-path poc/Cargo.toml -p poc-02-jvm-environment` 从仓库根或 `poc/` 目录复跑（输出目录默认由 `CARGO_MANIFEST_DIR` 推导，不再依赖 CWD）。
> 本轮同时修正了两个**实验自身的缺陷**（详见 §8.1、§12 第 5 条）：PID 复用实验的身份探针原先在进程退出后才执行，导致启动时间分量全空；以及 `--out` 默认值为 CWD 相对路径，曾使 `scripts/quality-gate.sh` 把一次空运行误记为通过。

## 1. 基本信息

| 项目 | 内容 |
|---|---|
| PoC ID | POC-02 |
| 实验名称 | JVM 运行环境识别验证 |
| 规范依据 | JPA-09-004 §5（§5.1 目标 / §5.2 十三项探测范围 / §5.3 环境矩阵 / §5.4 八项重点验证 / §5.5 五条通过条件）；身份模型引 JPA-02-002 §8.3、§7.5、§7.6、§21.1 |
| 执行版本 | git `37b6c80` + 未提交工作区改动；`poc/poc-02-jvm-environment` release 构建 |
| 执行时间 | 2026-11-29 07:33:44–07:34:27（本地 +0800）；UTC 2026-11-28T23:33:44Z 起，完整一轮 wall=**18 360 ms**（本轮即 `scripts/quality-gate.sh` 的第 10 步，原始输出归档在 `docs/reports/evidence/20261128T233344Z/10-poc-02.log`） |
| 历史运行 | 同代码此前还跑过多轮（07:03 wall 14 241 ms、07:12 wall 17 696 ms、07:13 wall 17 704 ms、07:20 wall 18 043 ms）；历轮观测到的五元组层毫秒 Δ 落在 **0–38 ms** 区间（具体取值 0 / 1 / 4 / 5 / 38 ms），其中一次 Δ=0（两值完全相同）正是暴露「原判据依赖机器时序」缺陷、促成 C1 改为规则层判据的那次。历轮 Δ 均 ≤ 不确定半宽，**规则层结论一致**；仅本轮（07:33，即门禁第 10 步）的产物完整归档在 `poc/reports/data/`，前几轮的中间产物已被覆盖——报告中引用其数值处均按此口径说明 |
| 负责人 | 运行时/环境识别方向（首轮 PoC 执行人） |
| 工程位置 | `poc/poc-02-jvm-environment/`（`poc/` workspace 成员，不依赖任何 `jpa-*` Crate，遵循 JPA-09-005 §4.1） |
| 证据目录 | `poc/reports/data/POC-02-*`（14 个文件，共 99 893 B，见 §5）；门禁原始输出 `docs/reports/evidence/20261128T233344Z/` |
| 结论 | **PASS_WITH_LIMITATIONS**（详见 §15） |

## 2. 技术假设

对应 JPA-09-004 §5 的验证意图，逐条给出验证方式与实测结果：

| 编号 | 技术假设 | 验证方式 | 结果 |
|---|---|---|---|
| A1 | 仅靠 `java_home -V` / 单一命令不足以发现本机全部 JVM | 同时用 `java_home -V` 与文件系统扫描 `/Library/Java/JavaVirtualMachines`、`/opt/homebrew/{opt,Cellar}`、`/usr/local/opt`、`/Library/Internet Plug-Ins`，取差集 | **成立**。文件系统扫到 5 个可用 JDK，`java_home -V` 只列 3 个，漏检 2 个 keg-only 目录 |
| A2 | PID 不能作为 JVM 实例身份 | 用五元组 `(host_id, pid, process_start_time, pid_namespace, jvmInstanceId)` 构造「PID 相同」的碰撞样本，比较 PID-only 键、完整指纹，并把样本送进三态归并规则 `decide_reuse` | **成立且可证伪**。PID-only 键碰撞=true，实例 ID 全唯一，归并规则从不存在「拿不准就归为同一实例」的路径（§8.1） |
| A3 | 秒级进程启动时间足以区分实例 | 三个实例在同一秒启动，比较 `ps -o lstart` 字符串 | **不成立**（本轮最重要的负结果）。同秒实例的 `lstart` 字符串完全相同，必须引入毫秒级来源 |
| A4 | Attach 禁用/JMX 未开启时能输出明确状态而非猜测 | 真实启 3 个 JVM，其中一个带 `-XX:+DisableAttachMechanism`，另一个带 `-Dcom.sun.management.jmxremote`；对每个实例跑 8 条 `jcmd` 诊断命令 | **成立**。被禁用实例 7/9 能力落 `UNAVAILABLE`，1 项落 `UNKNOWN`，无一被猜成「支持」 |
| A5 | Rust 侧无需 JVM 依赖库即可完成探测 | 全部探针走 `Command` + `libc` 系统调用（`uname`/`geteuid`）+ 文件系统，无 JNI、无 JVM 工具库链接 | **成立**。单二进制 930 736 B，无外部动态依赖 |
| A6 | 容器维度可在本机实测 | `docker info` / `/proc/1/cgroup` / `/.dockerenv` / `/sys/fs/cgroup/cpu.max` 四路探针 | **不成立（受环境阻塞）**。daemon 未运行、macOS 无 `/proc`，按 JPA-02-002 §21.1 记 `UNAVAILABLE`，见 §12 |

## 3. 实验目标

验证 JPA 能否准确识别本机 JVM 进程、运行环境和诊断能力（§5.1），具体拆成三层：

1. **发现层**：`§5.2` 十三项（JVM 进程发现、PID、命令行、JVM 版本、JVM Vendor、Java Home、JVM 参数、操作系统、CPU 架构、容器环境、进程权限、Attach 可用性、JMX 可用性）能否在真实进程上全部取到或明确取不到。
2. **模型层**：`JPA-02-002 §8.3` 的实例身份五元组是否可实现、是否真的不只依赖 PID；能力档案（7 态）能否承载「不确定」。
3. **判定层**：`§5.5` 五条通过条件逐条给出 PASS / PASS_WITH_LIMITATIONS / CONDITIONAL / INCONCLUSIVE / FAIL 判定。

## 4. 实验环境

| 项目 | 实测值 | 采集方式 | 状态 |
|---|---|---|---|
| host_id | `CC396C8C-FF36-5914-93A7-BD56C0B901EF` | `ioreg -rd1 -c IOPlatformExpertDevice` → `IOPlatformUUID` | VERIFIED |
| hostname | `192.168.5.239` | `uname(3)` nodename | VERIFIED |
| OS | Darwin 25.6.0 / macOS 26.6.2 | `uname(3)` sysname+release，`sw_vers -productVersion` | VERIFIED / OBSERVED |
| CPU | Apple M1，物理核 8，逻辑核 8 | `sysctl machdep.cpu.brand_string / hw.physicalcpu / hw.logicalcpu` | VERIFIED |
| 内存 | 17179869184 B（16384 MiB） | `sysctl hw.memsize` | VERIFIED |
| 架构 | arm64，非 Rosetta 转译 | `uname(3)` machine + `sysctl sysctl.proc_translated`=0 | VERIFIED |
| 权限 | euid=501（`wangqingsong`，非 root、无 sudo 提权） | `geteuid(2)`；`USER` 环境变量记为 USER_PROVIDED | VERIFIED |
| 容器 | 不在容器内不可判定；`docker` CLI 28.3.2 存在，daemon 未运行 | `docker info` 退出码 1：`Cannot connect to the Docker daemon at unix:///Users/wangqingsong/.docker/run/docker.sock` | UNAVAILABLE |
| 可用 JDK | 5 个：JDK 8u202(x86_64)、Temurin 21.0.13.1(aarch64)、Homebrew openjdk@21(21.0.2)、Homebrew Cellar openjdk 21.0.2、JavaAppletPlugin 1.8.0_202 | `java_home -V` + 目录扫描 + `release` 文件 | 见 §8.2 |
| 实验用 JDK | `/opt/homebrew/opt/openjdk@21/bin/{java,javac,jcmd}`（21.0.2） | 该目录正是 `java_home -V` 漏检项，选用它同时验证「漏检的 JDK 依然可用」 | VERIFIED |

主机探针合计 **15 项**（`POC-02-host-environment.json` 的 `probe_count`）。

## 5. 实验数据

`poc/reports/data/` 下 14 个原始证据文件（均由 07:33:44Z 那一次执行产出，共 99 893 B）：

| 文件 | 字节 | 内容 |
|---|---|---|
| `POC-02-console.txt` | 10 395 | 全流程控制台留痕——直接复制自门禁归档 `10-poc-02.log`，因此与其余 13 个文件严格同源（上一版曾手工 `tee`，导致该文件与其余证据不同源，已修正） |
| `POC-02-host-environment.json` | 4 516 | 15 项主机探针 + 容器 6 字段，每项带 `state/method/evidence` |
| `POC-02-jdk-inventory.json` | 5 930 | 5 个 JDK 的版本/vendor/arch/来源/是否被 `java_home` 列出 + 扫描根 |
| `POC-02-jvm-records.json` | 16 513 | 3 个实例 × §5.2 十三项记录 |
| `POC-02-capability-profiles.json` | 11 584 | 3 份 `JvmCapabilityProfile`，每份 9 项能力 + 计数 |
| `POC-02-identities.json` | 3 134 | 3 个实例五元组身份 + **每项带 `start_time_ms_halfwidth_ms`**（本轮新增） |
| `POC-02-jcmd-timing.json` | 9 427 | 24 条 `jcmd` 调用的真实耗时与成功位 |
| `POC-02-pid-reuse.json` | 16 829 | 8 轮短命 JVM 样本（含存活期探针位）+ `PidReuseVerdict`（含 11 条归并判定用例） |
| `POC-02-concurrent-instances.json` | 424 | 三实例并发时 `ps` 与 `jcmd -l` 可见性对照 |
| `POC-02-verdict.json` | 12 453 | §5.5 五条判定 + §5.3 矩阵 + 限制清单 |
| `POC-02-summary.txt` | 8 301 | 人类可读结论摘要 |
| `POC-02-A-normal-stdout.txt` / `-B-no-attach-stdout.txt` / `-C-jmx-stdout.txt` | 各 129 | 被测 JVM 自报 pid/线程数，用于交叉验证 |

被测程序：`poc/poc-02-jvm-environment/assets/DemoJvm.java`（55 行，兼容 JDK 8 与 21；启动后打印自身 PID、线程数、`java.version`，然后进入低频循环保持存活）。

> 表中尺寸取 `ls -l`（含结尾换行）；控制台里程序自报的「写出 N 字节」是写入内容长度，因此恰好相差 1 B，不是数据不一致。

## 6. 实验方法

严格排除模拟，五个阶段全部走真实系统：

1. **主机环境**：`uname(3)`（libc FFI）、`sysctl`、`sw_vers`、`ioreg`、`geteuid(2)`、`docker info`、`/.dockerenv`、`/proc/1/cgroup`、`/sys/fs/cgroup/cpu.max`。
2. **JDK 库存**：`/usr/libexec/java_home -V` 解析 + 五个安装根目录扫描 + 读 `<home>/release` 取 `JAVA_VERSION/IMPLEMENTOR/OS_ARCH`；`release` 缺失或无 `IMPLEMENTOR` 时回退 `java -version`，回退也拿不到则落 `UNKNOWN`（不猜厂商）。
3. **进程发现**：`ps -axo pid=,lstart=,user=,comm=,args=` 与 `jcmd -l` 双来源对照，逐 PID 记录「ps 是否可见 / jcmd 是否可见 / 两者是否一致」。
4. **实例探测**：真实 `javac` 编译 `DemoJvm.java` → 用三种 JVM 参数组合各启一个存活实例 → 对每个 PID 依次跑 8 条 `jcmd` 诊断命令（`VM.system_properties`、`VM.command_line`、`VM.flags`、`VM.version`、`JFR.check`、`help`、`GC.heap_info`、`Thread.print`）→ 另跑 `VM.uptime` 取毫秒级运行时长 → 依结果构造 9 项能力档案。
5. **PID 复用**：顺序启停 8 个短命 JVM（每轮跑 `DemoJvm 1`，**在进程存活期 260 ms 后做身份探针**，再回收），观测真实 PID 与相邻启动间隔；再用两个**存活**实例的身份强行对齐 PID，检验完整指纹与归并规则能否区分。

关键纪律（对应 §5.5 第 4 条）：任何探针失败都必须产出 `state + reason + evidence`，禁止用默认值或「推测可用」填充。所有外部命令带硬超时（`jcmd` 20 s、其余 3–5 s），避免 attach 类探针挂死整轮。

## 7. 实验参数

| 参数 | 取值 | 说明 |
|---|---|---|
| `--rounds` | 8 | PID 复用实验轮数，每轮之间 sleep 120 ms 给内核回收 PID 的机会 |
| 每轮目标 | `java -Xmx64m -cp target/poc-02-classes DemoJvm 1` | 能存活约 1 s，保证身份探针发生在进程存活期（缺 class 目录时退回 `java -version`） |
| 探针前等待 | 260 ms | 给 JVM 走到能应答 attach 的时刻，否则 `VM.uptime` 必失败 |
| 场景 A `-XX` 参数 | `-Xmx128m -XX:+UseSerialGC` | 基线，Attach/JFR/诊断命令应全可用 |
| 场景 B `-XX` 参数 | `-Xmx128m -XX:+DisableAttachMechanism` | §5.4 第 7 项「Attach 禁用或不可用」 |
| 场景 C `-D` 参数 | `-Xmx128m -Dcom.sun.management.jmxremote -Dcom.sun.management.jmxremote.local.only=true` | JMX 可用性正样本 |
| JDK 版本 | Homebrew openjdk 21.0.2（arm64） | 另有 JDK 8u202（x86_64，走 Rosetta）作为版本负样本 |
| `jcmd` 超时 | 20 s | 超时即记 `timed_out`，不阻塞后续探针 |
| 进程数上限 | 3 个长驻 + 8 个短命 | 控制对本机的影响，不启动 Docker、不申请 root |

## 8. 实验结果

### 8.1 §5.4 第 2/3 项 —— 进程启停与 PID 复用（核心）

```
8 轮短命 JVM：不同 PID 8 个（25725→25741→25757→25773→25789→25811→25827→25843），本轮观测到内核复用 PID=false
存活期完成身份探针的轮次：8/8；实例 ID 全唯一=true；归并规则存在默认归并=false
实测相邻启动间隔：[615, 618, 614, 612, 610, 623, 612] ms，其中超出不确定半宽的对数=7/7，最小间隔=610 ms
终止后 3/3 个长驻 PID 已从进程表消失
构造同 PID 碰撞：五元组可区分=true，PID-only 碰撞=true，秒级启动时间可区分=false，毫秒级可区分=true
碰撞基准：两个存活且均有毫秒级启动时刻的 JVM 实例（存活实例 3 个）
区分依据：实例1(pid=25548): start=Sun Nov 29 07:34:16 2026 startms=1795908856793(VERIFIED)
        | 实例2(pid=25550, 强行对齐 PID=25548): start=Sun Nov 29 07:34:16 2026 startms=1795908856831(VERIFIED)
        → 毫秒分量 Δ=38 ms ≤ 不确定半宽±119 ms，仅用于指纹区分，不得用于启动先后排序
```

本轮把证据分成三层，避免结论依赖机器时序：

| 层 | 实测结果（07:33:44Z 归档轮） | 含义 |
|---|---|---|
| 观测层 | 8 轮 8 个不同 PID（25725→25843，步长 16–22），本轮**未**出现回绕；但 07:13 那轮出现过 99994→111 的高位→低位重置 | PID 空间会循环（环境相关，不可作为结论依据），不能当身份 |
| 精度层 | 相邻启动间隔 610–623 ms，均 > 不确定半宽 120 ms，7/7 对可区分 | 第二分量在「间隔≥±0.6 s」时有区分力；同秒并发实例（间隔≈5 ms）则没有 |
| 规则层 | 11 条归并判定用例（7 实测 + 1 同会话 + 3 构造），输出 DIFFERENT×9 / SAME×1（仅同会话）/ INDETERMINATE×2 | 确定性可重现，不依赖本轮时序巧合 |

> 观测层故意不作为结论依据：上一轮能看到 PID 从 99994 跳回 111，本轮却全是单调递增——内核 PID 分配策略不保证可重现。能把「不只依赖 PID」证死的是规则层（历轮运行结论一致）。

归并判定用例表（来自 `POC-02-pid-reuse.json`）：

| 用例 | 性质 | 判定 | 依据 |
|---|---|---|---|
| 实测：轮次 1 vs 轮次 2（25725 vs 25741） | 实测 | DIFFERENT_INSTANCE | pid 不同 |
| 实测：轮次 1 自身、同会话 | 实测 | SAME_INSTANCE | 同一探测会话内的同一进程对象 |
| 构造：强行对齐 PID（保留实测启动时刻） | 构造 | **INDETERMINATE** | 同秒启动且 Δ=38 ms ≤ ±119 ms |
| 构造：同 PID、同秒、毫秒差=1190 ms（10× 半宽） | 构造 | DIFFERENT_INSTANCE | Δ > ±119 ms，DIFFERENT 分支确实能触发 |
| 构造：同 PID、对侧无启动时间证据 | 构造 | **INDETERMINATE** | 证据缺失时不得归并 |

- **正证**：`jvmInstanceId` 用 UUIDv7，8 轮 8 个不同 ID（`POC-02-identities.json` + `POC-02-pid-reuse.json` 去重后 8/8 唯一），三个长驻实例 3/3 唯一。
- **反证（模型层）**：实例 2 的 PID 强行改成实例 1 的 PID 后，`pid_only_key` 相同（碰撞），完整指纹因 `startms` 相差 5 ms 而不同；但按不确定度归类，归并规则给出的是 **INDETERMINATE 而非 SAME_INSTANCE**——这正是 §5.5 第 1 条要的可复现证明。
- **关键负结果 1（保留）**：两个实例的 `ps -o lstart` 字符串完全相同（`Sun Nov 29 07:34:16 2026`），`start_time_separates=false`——**秒级精度不足以承担身份第二分量**。
- **关键负结果 2**：即使在毫秒级，Δ=38 ms（历轮观测值 0 / 1 / 4 / 38 ms）也小于 `VM.uptime` 反推带来的 ±119 ms 不确定半宽，所以「毫秒分量可区分」本质上是**碰巧的舍入差异**，不能当作可靠的排序或归并依据。因此本轮把 C1 的固定判据从「五元组指纹必须区分开」改为「归并规则必须永不默认归为同一实例」，并把区分力量化为「间隔 > 半宽才能区分」。历轮运行（Δ ∈ {0, 1, 4, 5, 38} ms）下该规则层结论一致。
- **实验自身缺陷的修正**：旧版 `spawn_short_jvm` 跑的是 `java -version` 并等其退出后才做探针，导致 8 轮样本的 `process_start_time`/`start_time_ms` 全为空（指纹只余 host+pid）。本轮改为启动存活约 1 s 的 `DemoJvm 1`，在存活期 260 ms 后做探针再回收——8/8 轮拿到真实启动时刻，才使精度层能量化。
- **环境限制**：macOS 无 `/proc/<pid>/ns/pid`，PID namespace 分量在本平台恒为 `UNAVAILABLE(NOT_SUPPORTED_ON_PLATFORM)`，模型保留字段但不假装它参与了区分。

高精度启动时刻的来源是本轮实测筛出的唯一可行路径（四条被排除的路也一并记录）：

| 候选来源 | 实测结果 |
|---|---|
| `ps -o lstart` | 可用但只有 **1 s** 精度，同秒实例不可分 |
| `jcmd <pid> VM.uptime` | **可用**，输出 `3.213 s` 形式（毫秒）；`start_ms = now − uptime`，误差半宽即 jcmd 往返耗时（实测 83–119 ms） |
| `jcmd <pid> VM.unique_id` | 不存在：`IllegalArgumentException: Unknown diagnostic command`（本轮补测，目标侧无现成唯一 ID） |
| `jcmd <pid> VM.up_time` | 不存在：`IllegalArgumentException: Unknown diagnostic command` |
| `sysctl kern.proc.pid.<pid>` | 不存在：`unknown oid`；且 libc 0.2.191 的 apple target 不导出 `kinfo_proc`，无法零风险 FFI |

### 8.2 §5.2 第 5 项 / §5.4 第 8 项 —— JDK 识别与漏检

| JDK 路径 | 版本 | Vendor | arch | `java_home -V` 列出 |
|---|---|---|---|---|
| `/Library/Java/JavaVirtualMachines/jdk1.8.0_202.jdk/…` | 1.8.0_202 | UNKNOWN（`release` 无 `IMPLEMENTOR`，ProbeFailed） | x86_64 | ✅ |
| `/Library/Java/JavaVirtualMachines/temurin-21.jdk/…` | 21.0.13.1 | Eclipse Adoptium Temurin-21.0.13.1+2 | aarch64 | ✅ |
| `/opt/homebrew/opt/openjdk@21` | `openjdk version "21.0.2" 2024-01-16` | UNKNOWN | INFERRED | ❌ **漏检** |
| `/opt/homebrew/Cellar/openjdk/21.0.2/libexec/openjdk.jdk/…` | 21.0.2 | Homebrew | aarch64 | ❌ **漏检** |
| `/Library/Internet Plug-Ins/JavaAppletPlugin.plugin/…` | 1.8.0_202 | UNKNOWN | x86_64 | ✅ |

- **5 个中漏检 2 个** → 证明发现层必须「工具 + 目录扫描」双来源，单用 `java_home` 会漏 keg-only 安装。
- **3 个 vendor=UNKNOWN** → 正是 §5.4 第 8 项「JVM 版本无法可靠识别」的真实样本（JDK 8 的 `release` 无 `IMPLEMENTOR`；keg 符号链接目录没有可读 `release`，只能靠 `java -version` 的 OBSERVED 结果，且 arch 只能 INFERRED）。
- **环境漂移登记**：本轮上游假设称 `java_home -V` 只列 2 个 x86_64 JDK 8；实测已列出 3 个（含 Temurin 21 arm64）。漏检结论成立，但清单具体项已变化，如实登记。

### 8.3 §5.4 第 1 项 / §5.2 第 1 项 —— 多 JVM 并发可见性

```
同时可见性：ps 命中 3/3，jcmd -l 命中 2（禁用 attach 的那一个不应出现）
```

`jcmd -l` 走 attach 机制，看不见 `-XX:+DisableAttachMechanism` 的实例；`ps` 看得见。→ 发现层不能只依赖 attach 视图，否则会把「活着但不配合」的实例当成不存在。

### 8.4 §5.2 十三项探测与能力档案（§5.4 第 7 项、§5.5 第 3/4/5 条）

| 能力 | A-normal | B-no-attach | C-jmx |
|---|---|---|---|
| ATTACH | VERIFIED | UNAVAILABLE(DISABLED_BY_TARGET) | VERIFIED |
| JCMD_DIAGNOSTIC_COMMANDS | VERIFIED | UNAVAILABLE | VERIFIED |
| JFR_CONTROL | VERIFIED | UNAVAILABLE | VERIFIED |
| MEMORY_MBEAN | VERIFIED | UNAVAILABLE | VERIFIED |
| THREAD_INSPECTION | VERIFIED | UNAVAILABLE | VERIFIED |
| SYSTEM_PROPERTY_INSPECTION | VERIFIED | UNAVAILABLE | VERIFIED |
| CONTAINER_AWARENESS | UNAVAILABLE | UNAVAILABLE | UNAVAILABLE |
| INSTANCE_START_TIME_PRECISION | VERIFIED | UNKNOWN(DISABLED_BY_TARGET) | VERIFIED |
| HOST_CPU_CAPACITY | VERIFIED | VERIFIED | VERIFIED |
| JMX 可用性（记录字段） | UNAVAILABLE | UNAVAILABLE | **VERIFIED** |
| 状态分布 | V8 O0 I0 U0 X1 C0 | V1 O0 I0 U1 X7 C0 | V8 O0 I0 U0 X1 C0 |

（V=VERIFIED，O=OBSERVED，I=INFERRED，U=UNKNOWN，X=UNAVAILABLE，C=CONFLICTED；共 7 态。）

- **B 场景是 §5.5 第 4 条的正证**：9 项能力里 7 项 `UNAVAILABLE`、1 项 `UNKNOWN`，仅 `HOST_CPU_CAPACITY` 因走宿主侧探针仍 `VERIFIED` —— 没有把「拿不到」写成「不支持」，也没有把「不支持」写成「已验证」。
- **JMX 只有 C 场景 VERIFIED**：判定依据是 `VM.system_properties` 里的 `com.sun.management.jmxremote` 属性 + `jcmd help` 是否含 `ManagementAgent`；A 场景两者皆无 → `UNAVAILABLE`，不是猜的。
- **权限维度（§5.4 第 4 项）**：真实 root 进程 `pid=1 comm=/sbin/launchd` 可被 `ps` 读到属主，对其执行 `jcmd` 失败；负对照组 `read_dir /var/root` 返回真实 `EACCES`。分类落 `PRIVILEGED_TARGET`。「不同用户启动的 JVM」无法实测（不以 sudo 提权），见 §12。

### 8.5 §5.3 环境矩阵覆盖度

| 维度 | 规范要求 | 实测覆盖 | 状态 |
|---|---|---|---|
| Java | 8、11、17、21、25 | 8（1.8.0_202）、21（21.0.2 / 21.0.13.1）；缺 11、17、25 | PARTIAL |
| JVM | HotSpot 优先 | HotSpot（Temurin 21、Homebrew 21、Oracle 8） | COVERED |
| OS | Windows、macOS、Linux | 仅 macOS 26.6.2 | PARTIAL |
| 架构 | x86_64、ARM64 | arm64 原生 + x86_64 安装经 Rosetta | PARTIAL |
| 部署 | 本机、容器 | 仅本机，容器不可判定 | **MISSING** |
| 权限 | 同用户、不同用户、受限权限 | 同用户 + 受限权限（真实 EACCES 对照） | PARTIAL |

## 9. 性能数据

来自 `POC-02-jcmd-timing.json`（24 条真实 `jcmd` 调用）：

| 指标 | A-normal | B-no-attach（attach 被禁用） | C-jmx |
|---|---|---|---|
| 首条命令（`VM.system_properties`） | 233 ms | 76 ms（快速失败） | 231 ms |
| 后续 7 条命令 | 98–278 ms（均值 136） | 73–135 ms（均值 84） | 94–233 ms（均值 125） |
| 8 条命令合计 | 1 200 ms | 624 ms | 1 222 ms |

要点：

1. **attach 首次握手成本约 230–240 ms**，后续命令约 120 ms/条（每次都是独立 `jcmd` 进程 + 独立 attach）。要压到产品可接受的水位，正式实现必须**复用 attach 会话**而不是每命令起进程。
2. **attach 被禁用时是快速失败（约 75 ms）**，不是超时挂死 —— 说明「探测不可用能力」的成本可控，可以放进常规刷新循环。
3. **不确定半宽就是 jcmd 往返**：实测 `VM.uptime` 单次调用 83–119 ms，直接决定了启动时刻反推的精度上限（见 §8.1 关键负结果 2）。降低 attach 成本能**直接提升身份区分力**，不只是性能问题。
4. 整轮实验（15 项主机探针 + 5 个 JDK 识别 + 3 实例 ×9 探针 + 8 轮存活期探测启停 + `jcmd -l` 对照）wall=**18 360 ms**，其中每轮含 260 ms 存活等待 + 120 ms PID 回收间隔（共约 3.0 s）与 8 次 `VM.uptime` 探针（约 1.2 s）。

## 10. 正确性验证

| 检查项 | 判据 | 结果 |
|---|---|---|
| 实例 ID 唯一 | 8 轮短命 + 3 个长驻实例的 `jvmInstanceId` 去重 | 8/8、3/3 唯一，全为 UUIDv7（时间有序） |
| PID 不等于身份 | 对齐 PID 后 `pid_only_key` 相等而 `fingerprint` 不等 | 通过（true / true） |
| 身份分量 ≥3 | `identity_components` 最小值 | 4（B 场景），A/C 为 5 |
| 存活期探测 | `probed_while_alive_rounds / rounds` | 8/8（本轮修正后的硬指标；旧版为 0/8） |
| 归并规则不默认归并 | `merge_defaults_to_same` 必须为 false，且跨会话用例中无 SAME_INSTANCE | 通过（false） |
| 归并规则单元测试 | `cargo test -p poc-02-jvm-environment` | **7 passed / 0 failed**：同会话→SAME；host/PID 不同→DIFFERENT；秒级不同→DIFFERENT；毫秒 Δ>半宽→DIFFERENT；毫秒 Δ≤半宽→INDETERMINATE；证据缺失→INDETERMINATE；笛积遍历（2×4×3=24 组）跨会话永不返回 SAME |
| 状态七态齐备 | 输出中出现 VERIFIED / UNAVAILABLE / UNKNOWN / INFERRED / OBSERVED / USER_PROVIDED 共 6 态 | 通过；CONFLICTED 本轮无自然样本（已通过 arch 归一化避免误判，见 §12 第 5 条） |
| 原始证据可复核 | 每个 `ProbeValue` 带 `method`（真实命令行）+ `evidence`（输出片段） | 通过，抽查 `VM.uptime` 与 `java_home -V` 均可手工复现 |
| 不确定度结构化 | `start_time_ms_halfwidth_ms` 必须随值一起落盘 | 通过：A=83、C=119、B=null（attach 被禁用，值本身为 UNAVAILABLE） |
| 交叉验证 | `child.id()` 与 JVM 自报 PID 对比（`POC-02-*-stdout.txt`） | 一致（三实例各自 `self-reported pid` 与记录 PID 相同） |
| 失败不吞异常 | B 场景 8 条失败命令全部带 `failure` 文本 | 通过 |
| 架构判定不误报 | `os.arch=aarch64` 与 `uname -m=arm64` 归一后相等 | 通过（未出现伪 CONFLICTED） |
| 结论影响退出码 | FAIL 时必须非 0 | 通过（本轮 PASS_WITH_LIMITATIONS → exit 0；早期空运行被门禁误记 PASS 的缺陷已关，见 §12 第 8 条） |

## 11. 资源消耗

| 项目 | 实测 |
|---|---|
| 二进制体积 | 930 736 B（release，无外部动态依赖，未链接 JNI） |
| 依赖 | `serde`、`serde_json`、`uuid`(v7)、`libc` —— 4 个，均在 `poc/Cargo.lock` 内，未新增主仓依赖 |
| 峰值进程数 | 3 个长驻 JVM（各 `-Xmx128m`）+ 同时最多 1 个短命 JVM（`-Xmx64m`，存活≈1 s） |
| 外部命令调用 | 约 76 次（15 主机 + 5×2 JDK + 1 ps + 2 发现 + 24 jcmd + 3 VM.uptime + 8×(1 ps + 1 VM.uptime + 1 readlink + 1 date) 存活期探针 + 收尾 ps） |
| 证据产出量 | 14 个文件共 99 893 B（≈97 KB） |
| 对被试 JVM 的影响 | 只跑 `GC.heap_info` / `Thread.print` / `VM.*` 等只读命令，未执行 `JFR.start`、`GC.run`、`Thread.dump_to_file` 以外的侵入操作 |

## 12. 已知限制

程序自身的 `limitations` 输出（`POC-02-verdict.json`）加本轮人工补充：

1. **容器维度无法实测**：docker daemon 未运行，§5.4 第 5/6 项（容器 PID Namespace、容器 CPU/内存限制）只给出模型字段与 `UNAVAILABLE` 状态，没有真实数值。按 JPA-02-002 §21.1，「不在容器内」本身也不得写成「已验证非容器」。
2. **环境矩阵仅覆盖 macOS/arm64**：Windows/Linux 与 Java 11/17/25 本机无安装样本，§5.3 六维中「部署」为 MISSING、其余三维 PARTIAL。本轮不安装新 JDK、不启动 Docker daemon。
3. **不同用户启动的 JVM 无法实测**：不以 sudo 提权，只以真实 root 进程（pid=1）与真实 `EACCES` 对照组验证判定分支的正确性，未验证「另一普通用户属主的 JVM」路径。本轮把这个缺口显式建模为能力项 `cross_user_attach`，状态 `UNKNOWN`、原因 **`OUT_OF_SCOPE`**（而非 `PERMISSION_DENIED`），证据写明「本轮未创建第二个用户的 JVM」——避免把未实测当已验证（`POC-02-capability-profiles.json`）。
4. **`ps -o lstart` 秒级不足**（§8.1 关键负结果 1）：同秒启动的实例字符串完全相同；可用高精度来源 `jcmd VM.uptime` 依赖 attach，被禁用 attach 的实例（B 场景）拿不到，Linux 上应改用 `/proc/<pid>/stat` 的启动时刻。**身份模型的 start_time 分量必须带精度元数据**，否则会给出「看起来一样所以是同一实例」的错误合并。
5. **身份探针必须在进程存活期完成**（本轮修正的实验缺陷）：旧版对 `java -version` 这种毫秒级生命周期的进程先等退再回读，8 轮样本的启动时间分量全为空——当时记录的「无法证明第二分量有效」其实是**采样时机错**，不是模型无效。改为跑 `DemoJvm 1`（存活≈1 s）并在 260 ms 后探测，8/8 轮拿到真实值。结论：对已退出实例重建身份在纯外部视角下仍不可行，正式实现必须在进程存活期落盘身份（对应 WP-P2 的实例注册表）。
6. **`VM.uptime` 反推的系统误差大于被比较量**：不确定半宽 = jcmd 往返耗时（实测 83–119 ms），而同一秒内两个实例的毫秒 Δ 只有 0–38 ms。因此毫秒分量**只能当指纹、不能当排序依据**；严格时序必须依赖 JFR/事件侧时间戳（POC-06 处理）。区分力量化为「启动间隔必须 > ±半宽」：本轮 8 轮实测间隔 610–623 ms，均超出半宽，7/7 对可判 DIFFERENT。
7. **本轮上游假设的环境漂移**：`java_home -V` 现在列 3 个 JDK（含 Temurin 21 arm64），非计划所记 2 个 x86_64 JDK 8；漏检结论不变，已登记为计划偏差。
8. **PoC 门禁与 CWD 耦合曾产生假阳性**：`--fixtures/--out` 默认值是相对路径，从仓库根跑时指到仓库外，四源全空但仍产出一份「0 事件」报告；且 PoC 无论 PASS/FAIL 都 exit 0，导致 `scripts/quality-gate.sh` 记为通过。本轮已修：默认路径与 CWD 解耦、新增 C0 前置检查（四源必须非空）、FAIL→exit 1、输入缺失→exit 2，并把 poc workspace 纳入 fmt/clippy/test 三道门禁。
9. **证据文件含用户主目录路径**：`method`/`evidence` 里保留了真实命令行（如 `-cp /Users/…/target/poc-02-classes`、docker socket 路径）。P0 已接受同一状态（证据可复核优先），但正式发布前必须按 JPA-02-002 §21.2 对证据做路径属主化，已记入风险登记表。
10. **未覆盖 §5.2 的「JVM 参数」全量口径**：`VM.flags` 只回非默认标志，需 `-all` 才有全集；本轮按可用性而非完整性取证。

## 13. 风险分析

| 风险 | 本轮证据 | 影响 | 处置建议 |
|---|---|---|---|
| PID 复用导致诊断数据串实例 | 模型层碰撞实验：PID-only 键必然相等 | 高（错误归因，历史事故型缺陷） | 身份一律走五元组 + UUIDv7；PID 只作定位句柄（JPA-02-002 §7.5） |
| 第二分量精度不足导致误合并 | 同秒 `lstart` 相同；历轮毫秒 Δ ∈ {0, 1, 4, 5, 38} ms，均小于 ±83–119 ms 半宽 | 高 | start_time 必须带精度与不确定度；归并判定采用三态（SAME / DIFFERENT / **INDETERMINATE**），对应 `decide_reuse` 与 kernel `Timestamp::compare`；绝不在不确定时默认归并 |
| attach 视图不完整 | `jcmd -l` 2/3 vs `ps` 3/3 | 中（漏实例，用户以为工具失灵） | 发现层双来源合并，输出「不可见原因」；attach 失败落 `UNAVAILABLE(DISABLED_BY_TARGET)` |
| 每命令重新 attach 的成本 | 122 ms/条 × N | 中（大实例数下扫描线性变慢） | 复用 attach 会话 / 批量命令；设置并发上限与超时 |
| 容器内误判宿主容量 | 容器探针全 `UNAVAILABLE`，无法验证 | 高（线程池按宿主核数开线程 → 被 cgroup 限流） | Linux 侧必须读 cgroup v2；未读到前容量标 UNKNOWN，不得回落宿主值 |
| JDK 8 无 `IMPLEMENTOR` | 3/5 安装 vendor=UNKNOWN | 低（仅影响展示） | vendor 允许多级退路与 UNKNOWN，UI 显示「未知厂商」而非空 |
| 单平台结论外推 | 六维矩阵 1 MISSING + 3 PARTIAL | 中 | 把 Windows/Linux/容器列为 P2 入口前必须补的 PoC 复测项（对应 R-14/R-15 登记） |

## 14. 备选方案

| 决策点 | 已采用 | 备选 | 取舍理由 |
|---|---|---|---|
| 实例身份 | 五元组 + UUIDv7 | 仅 PID；PID+启动时刻（无 host） | 前者在 PID 复用与容器内外两种场景下均可区分；后者跨主机不成立 |
| 高精度启动时刻 | `jcmd VM.uptime` | `ps -o lstart`；`proc_pidinfo`（`KERN_PROC_PID`）；`/proc/<pid>/stat` | 本轮唯一实测可用且毫秒精度的 macOS 手段。`proc_pidinfo` 需要额外 FFI 结构（libc apple 不导出 `kinfo_proc`），留作 Linux/正式实现的高精度方案 |
| 进程发现 | `ps` + `jcmd -l` 双来源 | 只用 `jcmd -l`；只用 `ps` | 单来源各有盲区（§8.3） |
| JDK 发现 | `java_home -V` + 目录扫描 | 只用 `java_home`；扫 `PATH` 上的 `java` | 前者能覆盖 keg-only；`PATH` 只能给一个 |
| 能力状态 | 7 态 + 带证据的 `ProbeValue<T>` | 布尔「支持/不支持」；三态 | 布尔会把「拿不到」误报成「不支持」，直接违反 §5.5 第 4 条 |
| Attach 探测 | 真实起禁用实例做负样本 | 仅文档约定 | 不做负样本就无法证明「不伪装」（§5.5 第 4 条要求的是可证伪行为） |
| 权限判定 | 属主 uid vs `geteuid()` + 真实 EACCES 对照 | 只判断 `geteuid()==0` | 前者能区分「同用户 / 需提权 / 其他用户」三类 |

## 15. 结论

**PASS_WITH_LIMITATIONS**（JPA-09-004 §22.2 定义：目标达成，但存在不影响主要结论的限制条件）。

§5.5 五条通过条件逐条判定：

| 编号 | 通过条件 | 判定 | 关键依据 |
|---|---|---|---|
| C1 | JVM 实例身份不只依赖 PID | **PASS** | 规则层：PID-only 键碰撞、实例 ID 8/8 全唯一、存活期探测 8/8 轮、归并规则无「默认归为同一实例」路径、11 条判定用例同时覆盖 DIFFERENT 与 INDETERMINATE；五元组层本轮也成立（可区分=true）；身份分量最少 4 个。限制：毫秒 Δ=38 ms 落在 ±119 ms 不确定度内，故该分量仅作指纹不作排序（五元组层若不能区分则降为 PASS_WITH_LIMITATIONS） |
| C2 | 能够区分 Host CPU Capacity 与 Container CPU Limit | **PASS_WITH_LIMITATIONS** | 宿主逻辑核=8（VERIFIED）与容器 CPU 配额为模型独立字段，但容器侧真实数值不可得 |
| C3 | 无权限时返回明确状态 | **PASS** | 真实 root 进程 jcmd 失败 + `read_dir /var/root` 真实 EACCES 被归类为 `PermissionDenied`；vendor 不可识别时落 UNKNOWN 而非猜测 |
| C4 | 不支持的能力不伪装成支持 | **PASS** | 显式标注 10 项 `UNAVAILABLE/UNKNOWN`；B 场景 7/9 能力不可用且带原因 |
| C5 | 能够输出 JVM Capability Profile | **PASS** | 3 份档案 × 9 项能力，7 态计数 + 影响说明 |

判定结论：

1. **JVM 运行环境识别在 Rust 侧技术上可行**，无需 JNI、无需第三方 JVM 工具库。
2. **身份模型的必要条件已被证伪补齐**：只加 PID 之外的第二个分量还不够，该分量还必须**带精度与不确定度**，而且归并结论必须是三态（SAME / DIFFERENT / **INDETERMINATE**）而非两态。这是本轮对原设计最有价值的修正：上一轮把「毫秒能分开」当结论，本轮实测证明那只是舍入巧合，真正的结论是「间隔小于探针半宽时必须回答不确定」。
3. **限制集中在环境而非技术**：容器、多 JDK 版本、多 OS、多用户四类矩阵维度受本机条件阻塞，属于**必须在后续阶段复测**的开放项，不能因为 POC-02 PASS 而视为已解决。
4. 与计划一致：本轮不判定 M0/M1 达成，POC-02 的 PASS_WITH_LIMITATIONS 仅解除「JVM 环境识别方向可继续」的门槛。

## 16. 架构决策建议

形成 **ADR-003《JVM 实例身份与能力模型》**（`docs/adr/JPA-ADR-003-JVM实例身份与能力模型.md`），核心决策六条（D1–D4 为首轮已定，D5–D6 本轮新增）：

1. **D1 身份**：`JvmInstanceIdentity = (host_id, pid, process_start_time{value, precision, clock_domain}, pid_namespace, jvm_instance_id: UUIDv7)`。`pid` 仅作定位句柄，任何跨时刻引用一律用 `jvm_instance_id`（落实 JPA-02-002 §7.5/§8.3）。
2. **D2 时间分量精度**：`process_start_time` 与 `Timestamp` 一样必须携带精度、**不确定半宽**与钟域；比较规则复用 kernel 的三态（可比较 / 已映射可比较 / 不可确定）。实例归并判定固定为 `decide_reuse` 四步：同会话 → SAME；host/PID 不同 → DIFFERENT；秒级不同 → DIFFERENT；否则比毫秒，`|Δ| > 半宽` → DIFFERENT，`|Δ| ≤ 半宽` 或证据缺失 → **INDETERMINATE**（保持为两个独立实例，交由后续 attach 握手/JFR 运行标识确认）。**任何情况下都不得在不确定时默认归为同一实例**（落实 JPA-02-002 §7.6）。本轮已补测：HotSpot 21 的 `jcmd` 不提供 `VM.unique_id`，目标侧无现成唯一 ID，因此该规则不能等“更好的探针”，必须当场就能给出 INDETERMINATE。
3. **D3 能力档案**：所有环境/能力判定统一为 7 态 `ProbeValue<T>{value, state, method, evidence, reason}`；`UNAVAILABLE` 必须带 `UnavailableReason`（区分「平台无此概念」/「目标禁用」/「权限不足」/「服务未运行」/「探针失败」/「超出范围」）。禁止以布尔值或默认值代替未知。
4. **D4 发现层**：进程发现与 JDK 发现都必须多来源合并并保留来源分歧（`ps` vs `jcmd -l`；`java_home` vs 目录扫描），来源不一致时输出 `CONFLICTED` 而不是择一采信。
5. **D5 实例注册时机**（本轮新增）：身份必须在进程**存活期间**采集并落盘（`probed_while_alive` 必须是硬指标），对已退出进程不得回溯重建身份。
6. **D6 不确定原因分类**（本轮新增）：`UnavailableReason` 必须区分 `OUT_OF_SCOPE`（本轮未覆盖）与 `NOT_SUPPORTED_ON_PLATFORM`（结构性不存在）/ `SERVICE_NOT_RUNNING` / `PERMISSION_DENIED` / `DISABLED_BY_TARGET` / `PROBE_FAILED`；把“没测”写成“平台不支持”会直接违反 §5.5 第 4 条。

后续工作包影响：

- WP-P2 的 JVM 实例注册表必须在实例**存活期间**落盘身份（§12 第 5 条：已退出实例无法重建身份），并把 `probed_while_alive` 作为采集层硬约束。
- WP-P2/P3 的实例归并、多来源关联必须调用 `decide_reuse` 同形态的三态规则（ADR-003 D2），不得各模块自写「相等即同一」的归并。
- WP-P3 的 CPU 预算必须以「容器配额优先，取不到即 UNKNOWN」为口径（§13 第 5 行），R-15 保持开放直到 Linux/cgroup 实测完成。
- 诊断命令编排需引入 attach 会话复用（§9 第 1 条）；这不只是性能优化——降低 jcmd 往返能直接收紧 ±83–119 ms 半宽，从而提升身份区分力（§9 第 3 条），列为 P2 性能门槛项。
- 本 PoC 的 `JvmCapabilityProfile` 7 态与 `ProbeValue` 形态是 P2 `parser-*`/`analysis` 侧 `Provenance` 字段的直接输入，不得各模块自造枚举。
