# POC-18 实验报告：跨平台编译面矩阵 —— macOS 两臂实跑 / Windows 仅 check / Linux 未验证

> 依据 `JPA-09-004《技术验证与 PoC 计划》.md` §18（跨平台兼容验证）执行，报告结构遵循 §22.1，
> 结论分类遵循 §22.2，证据要求对应 §22.3。计划落点见 `JPA-09-001` §Stage 9.3（O3 最后一项）。
>
> **本实验证明的是「编译面」，不是「运行面」。** 一台机器能把 P7 新增 crate 交叉检查通过，
> 不等于它能在该平台上 attach 真 JVM、起 JFR、装载 JVMTI agent。运行面结论只有
> `POC-13`（JMX/Attach/Discovery）与 `POC-14`（诊断安全与开销）里**实际跑过的 macOS arm64 +
> macOS x86_64(Rosetta) 两台 JDK** 支撑；本平台之外的一切（Linux、Windows、容器）
> 在本报告中一律记 **未验证 / 编译面受阻**，**不得被读成「已通过」**（O3 + PD 族纪律）。
>
> **CI 的三平台 matrix 未推送即不作为证据**：本报告只采信本机 `cargo check --offline` 的原始
> 日志（`poc/reports/data/poc-18/matrix.log`，可由 `poc/poc-18-cross-platform/run-matrix.sh` 复跑）。

## 1. 基本信息

| 项目 | 内容 |
|---|---|
| PoC ID | POC-18 |
| 实验名称 | 跨平台编译面矩阵（§18：验证 P7 采集/诊断栈在多 target 上的可编译性与平台分叉点） |
| 本轮范围 | `jpa-domain` / `jpa-kernel` / 五个 `jpa-collector-*` / `jpa-diagnostics` 共 8 个 P7 crate 的**编译面**；运行面不在本 PoC 结论内（见 §12） |
| 规范依据 | JPA-09-004 §18、§22.1~§22.3；JPA-07-007《跨平台兼容规范》；计划 §Stage 9.3、Assumptions（无网/无 JDK 臂 ⇒ 记未验证） |
| 执行版本 | git HEAD `8194a7f`（P7 Stage 9.1c）之上的工作区；被测件 `crates/{domain,kernel,collector-core,collector-jmx,collector-attach,collector-jfr,collector-otel,diagnostics}` |
| 执行时间 | 2026-12-05（UTC 04:22，见 matrix.log 头） |
| 负责人 | 数据基础设施方向（P7 Stage 9 / O3 收口） |
| 测量件 | `poc/poc-18-cross-platform/run-matrix.sh`（逐 target `cargo check --offline`，PASS/BLOCKED/FAIL/UNVERIFIED 四态分类），原始日志 `poc/reports/data/poc-18/matrix.log` |
| 结论 | **CONDITIONAL**（macOS arm64 + macOS x86_64 两臂编译面 PASS；Windows 编译面 BLOCKED；Linux 两 target UNVERIFIED；运行面仅 macOS 两 JDK 有实证，见 §8/§12/§15） |

## 2. 技术假设

| 编号 | 技术假设 | 验证方式 | 结果 |
|---|---|---|---|
| A1 | P7 采集/诊断栈不绑定单一架构，arm64 与 x86_64 两条 macOS target 都能编译 | `cargo check --offline --target {aarch64,x86_64}-apple-darwin` | **成立**：两臂均 CHECK-PASS（§8 行 1/2） |
| A2 | 平台差异集中在少数几个已用 `cfg` 圈住的适配点，不存在散落的隐式 unix 假设 | grep `crates/**` 的 `cfg(target_os/unix/windows)` 并逐个归属 | **成立**：P7 相关分叉点 4 处 + 1 处 classpath 常量，见 §6 平台差异适配层清单 |
| A3 | Windows 目标可在本机 `cargo check` | `cargo check --offline --target x86_64-pc-windows-msvc` | **不成立（编译面受阻，非代码错误）**：native 依赖 `libsqlite3-sys` 的 build script 用 macOS clang 编 `sqlite3.c` 找不到 `stdlib.h`（无 Windows SDK/MSVC 头）。记 BLOCKED，**不记 PASS、也不记 FAIL**（§8 行 3） |
| A4 | Linux 目标可在本机 `cargo check` | `rustup target list --installed` | **不成立（未验证）**：两个 Linux target 均未安装且无网可装 ⇒ UNVERIFIED（§8 行 4/5），按计划 Assumptions 记「未验证」 |

## 3. 实验目标

1. 交出 P7 新增 crate 在**尽可能多 target** 上的编译面矩阵，把「实跑通过」「编译面受阻」「未安装故未验证」三类**明确分开**，不许混。
2. 列出跨平台适配层的**具体分叉点**（谁在什么 `cfg` 下走什么实现），使 §18 的「平台差异」可核对、可 grep。
3. 给出 **JVM 兼容性矩阵**的现状快照：哪些 JDK 版本有实测臂、哪些是空白（对齐 POC-13/14 的真实覆盖，不夸大）。
4. **不**宣称任何未在 macOS 之外平台跑过运行时行为。

## 4. 实验环境

来自 `rustup`/`cargo` 实测（可 `rustup show` 复现）：

| 项 | 值 |
|---|---|
| OS | Darwin 26.7.3（macOS，arm64 主机） |
| 宿主 target | `aarch64-apple-darwin` |
| 已安装 Rust target | `aarch64-apple-darwin` / `x86_64-apple-darwin` / `x86_64-pc-windows-msvc` / `wasm32-unknown-unknown`（见 matrix.log 头；`wasm32` 与 JVM 采集无关，不参与本矩阵） |
| 未安装 target | `x86_64-unknown-linux-gnu` / `aarch64-unknown-linux-gnu`（无网 ⇒ 不安装） |
| C 工具链 | Apple clang 21（仅宿主 macOS 可用；无 Windows SDK / MSVC / Linux sysroot） |
| 网络 | 全程 `--offline`；不下载 target、不下载 crate |

## 5. 实验方法

`poc/poc-18-cross-platform/run-matrix.sh`：

1. `exec < /dev/null` + `export LC_ALL=C`（BSD grep 与 zsh 展开陷阱的既有纪律）。
2. 对每个 target 先查 `rustup target list --installed`；不在册 ⇒ 直接记 `UNVERIFIED`，不尝试编译（避免 cargo 报「target not supported」被误读成代码问题）。
3. 在册则跑 `cargo check --offline --target <T> -p <8 个 P7 crate>`：
   - 退出码 0 ⇒ `CHECK-PASS`；
   - 非 0 且本轮日志块内出现 `error occurred in cc-rs` ⇒ `CHECK-BLOCKED`（原生工具链缺失，不代表目标平台代码不可编译）；
   - 其余非 0 ⇒ `CHECK-FAIL`（真实代码编译错误）。
4. `CHECK-BLOCKED` 的判定只扫**本轮 target 之后追加的行**（`tail -n +$start`），避免被前序 target 的历史污染（PD 族：分类器的正确性就是结论的可信度上限）。

## 6. 平台差异适配层清单

P7 相关的 `cfg` 分叉点（`grep -rn 'cfg(target_os\|cfg(unix\|cfg(windows' crates/` 可复核）：

| # | 位置 | 分叉 | 语义 / 风险 |
|---|---|---|---|
| P1 | `crates/kernel/src/procres.rs:71/75/79` | `MAXRSS_RAW_UNIT`：macOS=Bytes、Linux=KiloBytes、其他=Bytes | `getrusage().ru_maxrss` 原始单位跨平台不同；写死 Bytes 会让 Linux RSS 少报 1024 倍、内存预算形同虚设 |
| P2 | `crates/kernel/src/procres.rs:119-140` | `process_memory()`：macOS 只给峰值（current=None）、Linux 另读 `/proc/self/statm`、非 mac/linux ⇒ `Err(unsupported_probe)` | 平台不支持映射为 `QualityState::Unavailable`，不是报错 |
| P3 | `crates/kernel/src/procres.rs:174/183` | Linux `/proc/self/statm` 当前 RSS；`current_page_size_bytes()` 走 `sysconf`（`cfg(unix)`） | `/proc` 是 Linux-only 通道，Windows/macOS 不可用 |
| P4 | `crates/collector-core/src/bridge.rs:310-314` | `CLASSPATH_SEPARATOR`：windows=`;`、非 windows=`:` | Java `File.pathSeparator` 不是 `std::path::MAIN_SEPARATOR`；Windows 上误用会直接坏（源码注释已点名「POC-18 的 Windows 臂只跑 cargo check，故这条正确性靠构造挡住而非实跑发现」） |
| P5 | `crates/collector-core/src/bridge.rs:998-1012` | `exit_status_to_code`：`cfg(unix)` 取 `signal()`、非 unix 退 `-1` | 被 SIGKILL 与被 OOM 杀的桥在开销画像里要可区分；Windows 无 signal 语义 |
| P6 | `crates/collector-attach/src/discovery.rs:195-234` | ProcFs 臂读 `/proc/<pid>/{cmdline,exe}`（Linux-only）；主路径走 `ps`/`jps`/`jcmd -l` 跨平台 | macOS 上 ProcFs 臂读不到属正常，靠 `ps`/`jps` 交叉核对；容器内 JVM 只有 ProcFs 可见时 macOS 会读漏（计划风险表已披露） |
| P7 | `crates/agent-jvmti/`（build.rs + `jvmti_agent.c`） | `cc` 编译 C 胶水，arm64 / x86_64 两臂分别编 | 依赖 `jvmti.h` 与目标 C 工具链；本 PoC 未把它纳入 check 列表（Windows check 在到达它之前已因 sqlite BLOCKED） |

> 结论：P7 代码里的平台假设**没有散落的裸 `#[cfg(unix)]`**（storage/audit 里的 unix 门属于既有 P0~P6 件，非本轮新增），新增采集/诊断面的分叉集中在 `procres`、`bridge`、`discovery` 三处，均可 grep 核对。

## 7. JVM 兼容性矩阵（现状快照，对齐 POC-13/14）

`JPA-08-002` §要求 Java 8 / 11 / 17 / 21 / 25 五档；本机只装 **21（arm64 Temurin）** 与 **8u202（x86_64 Oracle，经 Rosetta）** 两台 `javac`（`/usr/libexec/java_home -V` 全量在册）。

| JDK | 架构 | attach | JMX | JFR | Heap Dump | Thread Dump | JVMTI agent | 结论 |
|---|---|---|---|---|---|---|---|---|
| 21 | arm64 | 实测 SUPPORTED | 实测 SUPPORTED（九族全读到点） | 实测 SUPPORTED | 实测 SUPPORTED | 实测双通道 | 实测装载（E 臂） | **全臂（21 全臂）** |
| 8u202 | x86_64 (Rosetta) | 实测 SUPPORTED | 实测 SUPPORTED（部分族 PARTIALLY_SUPPORTED） | **UNAVAILABLE**（8u262 前无 JFR） | 实测（走 jcmd） | 实测双通道 | 装载实测（JDK8 do_stop 崩溃已修） | **部分臂（8 部分臂）** |
| 11 | — | 未测 | 未测 | 未测 | 未测 | 未测 | 未测 | **未验证** |
| 17 | — | 未测 | 未测 | 未测 | 未测 | 未测 | 未测 | **未验证** |
| 25 | — | 未测 | 未测 | 未测 | 未测 | 未测 | 未测 | **未验证** |

> 11 / 17 / 25 **未验证**的理由是环境不可得（本机无此 JDK、无网安装），**不是**「通过」。跨架构（x86_64-on-arm64 via Rosetta）行为在 8 臂单独披露并标 `PARTIALLY_SUPPORTED`（计划风险表 JDK-8-Rosetta 条目）。

## 8. 实验结果（编译面矩阵）

原始逐行见 `poc/reports/data/poc-18/matrix.log`（`grep '^RESULT'` 可取全部结论行）：

| # | target | 动作 | 结果 | 判读 |
|---|---|---|---|---|
| 1 | aarch64-apple-darwin | cargo check --offline（实跑） | **CHECK-PASS** | 宿主 arm64 编译面成立 |
| 2 | x86_64-apple-darwin | cargo check --offline（交叉实跑） | **CHECK-PASS** | macOS x86_64 交叉编译面成立 |
| 3 | x86_64-pc-windows-msvc | cargo check --offline | **CHECK-BLOCKED** | native 依赖 `libsqlite3-sys` 的 `cc` 找不到 `stdlib.h`（无 Windows SDK/MSVC 头）；**代码层未证伪，也未证实** |
| 4 | x86_64-unknown-linux-gnu | 未编译 | **UNVERIFIED** | target 未安装且无网 |
| 5 | aarch64-unknown-linux-gnu | 未编译 | **UNVERIFIED** | target 未安装且无网 |

## 9. 性能数据

不适用。本 PoC 是编译面验证，不含运行时性能测量；性能/开销画像见 `POC-13`（JMX 采集开销）与 `POC-14`（诊断开销，A/B/C/E/F/G 六臂）与 `docs/reports/baseline/P7-诊断开销画像.md`。

## 10. 正确性验证

- 分类器自证：把 windows 判为 `CHECK-BLOCKED` 而非 `CHECK-FAIL` 的唯一依据是本轮块内出现 `error occurred in cc-rs`（matrix.log line 123）。这防止把「工具链缺失」误报成「代码写错」，也防止把「工具链缺失」粉饰成「PASS」。
- 编译面矩阵本身由 cargo 退出码决定，非纸面推断；复跑 `run-matrix.sh` 应得同样五条 RESULT。

## 11. 资源消耗

单次矩阵 = 8 crate × 至多 3 target 的增量 `cargo check`，产物落 `target/<triple>/`。无 JVM 起停，无网络。

## 12. 已知限制

1. **只证编译面，不证运行面**：Linux/Windows 上能否真正 attach、跑 JFR、装 agent，本 PoC **一概未测**。
2. **Windows BLOCKED ≠ 通过也 ≠ 失败**：`libsqlite3-sys`（storage 传递依赖）的 C 构建挡住了 check，Rust 代码层没走到类型检查终点。要真正验证 Windows 编译面需一台装了 MSVC + Windows SDK 的机器（本机无）。
3. **Linux 完全未验证**：target 未安装且无网。
4. **JVM 11/17/25 未验证**：本机无对应 JDK（见 §7）。
5. **CI 三平台 matrix 未推送**：不作为证据（PD 族纪律），只有本机日志算数。
6. `wasm32-unknown-unknown` 已装但与 JVM 在线采集无关，不参与本矩阵。

## 13. 风险分析

对齐 `JPA-P0-技术风险登记表.md` 与 `JPA-P7-入口门禁判定与合规偏差.md` §7（P7 风险已定号 **R-66~R-73**，本实验不新开风险号，归入既有项）：

| 风险 | 归属既有编号 | 触发信号 | 缓解 |
|---|---|---|---|
| 跨平台编译面假绿（把 BLOCKED 读成 PASS） | **R-72**（先射箭再画靶同族） | 报告出现「Windows 通过」字样 | 四态分类 + 只扫本轮块内的 cc-rs 判据；本报告 §8 明写 BLOCKED |
| `cfg` 分叉点在未测平台上走错分支 | **R-69**（缺 Linux 臂） | Linux 上 RSS 单位/ProcFs 行为与 macOS 不同 | §6 清单逐点定位；Linux 记未验证，不外推结论 |
| JVM 兼容矩阵被读成全版本兼容 | **R-69**（2/5 臂） | 有人拿本报告说「支持所有 JDK」 | §7 明标 11/17/25 未验证；结论只用「已实测的 21 arm64 + 8 x86_64」两臂 |

## 14. 备选方案

- **用 CI 三平台 matrix 代替本机**：被计划明确否决（未推送即不作为证据）；且 CI 也解决不了 Windows 需 MSVC SDK 这一 native 依赖问题。
- **给 Windows 装 MSVC 交叉工具链再 check**：本机是 macOS，无合法离线途径获取 Windows SDK；且引入新外部依赖违反 O4。故记 BLOCKED 不强行绕过。
- **裁剪 crate 列表躲开 native 依赖（去掉 storage 传递依赖）**：会让「矩阵」失真（真实产品图就是含 storage 的），属"先射箭再画靶"，不采纳。

## 15. 结论

**CONDITIONAL。** P7 新增的 domain/kernel/collector×5/diagnostics 共 8 个 crate，在 **macOS arm64 与 macOS x86_64 两条 target 上编译面 PASS**；跨平台适配层集中在 `procres`/`bridge`/`discovery` 三处 `cfg` 分叉 + 一处 classpath 常量，均可 grep 核对。Windows 因 native 依赖（`libsqlite3-sys` 的 C 构建）缺工具链而 **BLOCKED（编译面受阻，非代码错误）**；两个 Linux target **未安装故 UNVERIFIED**；JVM 兼容矩阵只有 **21（全臂）+ 8（部分臂）** 有实测、**11/17/25 未验证**。

> 交付纪律：本 PoC 补齐 O3 最后一项，但**没有把任何未跑过的平台/JDK 写成通过**。

## 16. 架构决策建议

1. **把 P7 新增 crate 的跨 target 编译纳入 CI 建议项**，但 CI 的 Linux/Windows 臂必须先解决 native 依赖（libsqlite3-sys 需目标平台 C 工具链）才能算「编译面通过」，否则与本机一样只能记 BLOCKED；建议在 JPA-07-007 落地时把「storage 的 sqlite 可选化 / 预编译」列为前置。
2. **平台分叉点收敛**：`procres`/`bridge`/`discovery` 的 `cfg` 已集中，后续新增采集适配器应沿用「能力不可用 ⇒ `QualityState::Unavailable`（走 `unsupported_probe`），不是向用户报错」这一口径。
3. **不将 JVM 兼容矩阵外推**：任何「支持 Java N」的对外声明，必须有该版本的真机臂；11/17/25 在补齐前维持「未验证」。
