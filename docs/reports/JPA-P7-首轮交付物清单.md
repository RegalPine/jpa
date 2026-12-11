# JPA-P7 首轮交付物清单

P7 = 在线监控与诊断。本清单是「P7 对外交付了什么、以什么口径、哪里没做」的**唯一落盘处**；易变数（crate 计数、测试四式、digest、blob 数字）只在本节存权威值，其余文档只引不存。结构逐节沿用 `JPA-P6-首轮交付物清单`（§0~§8）。判定纪律：evidence-grade——每个数字实测、每个偏差登记、每道门 rc=0、BLOCKED / UNVERIFIED 不得读成 PASS。

## 0. 已裁定口径（详见入口文档 §0 / §0.3）

| # | 口径 | 一句话 |
|---|---|---|
| **O1** | 版本与可见性冻结（第四次沿用） | `[workspace.package] version` 保持 **`0.5.0`**；`nav.rs` 的 `View` 仍 `{Overview, Tasks, Settings}`，Monitor / Diagnostics 面保持 `Reserved` |
| **O2** | WP-P7-006 不做 UI | 裁为 **CLI/headless 等价面** + `visualization` 侧时序数据模型与降采样纯函数，无 egui Widget（⇒ **D-109**）；**永远不得因「有 CLI」写成 UI 已交付** |
| **O3** | PoC 门禁 CONDITIONAL | POC-13/14/18 不作 Stage 0 硬前置，随各 Stage 补验；**PoC 报告未出的 WP 台账最高只能 CONDITIONAL，缺测臂（JDK 11/17/25、Linux/Windows）逐条进风险表**（⇒ **D-110**） |
| **O4** | 零新增外部依赖 + 自研 Bridge 协议 | 不引 `tonic`/`prost`/`opentelemetry-proto`/`hyper`/`axum`；IPC 采版本化 JSON Lines（`JPA-03-002 §15.5`） |
| **O5** | 补 GAP-2 | Stage 0.1 建 `JPA-07-009`（六节定稿 + 三节占位），发布门禁七条判据定义出处落其 §9 |
| **O6** | 不建 `collector-profiler` | async-profiler / perf 离线不可得、dtrace 受 SIP ⇒ CPU 采样走 JFR `jdk.ExecutionSample` + `settings=profile`，Wall-clock 走 Thread Dump 差分（⇒ **D-107**） |
| **O7** | JVMTI 路线 + 规范回写 | WP-P7-011 后端为 Rust/C 胶水 JVMTI agent（`cc` 编 cdylib、`Agent_OnAttach` 装载、只追 `javac -g`）；无 ASM/ByteBuddy 做不到方法级回调（⇒ **D-108**） |
| **C1** | diagnostics 归 P7 还是 P8 | 采 `JPA-09-005`：P7 建 `crates/diagnostics` 所需面，P8 只做充实（⇒ **D-104**） |
| **C2** | collector 包名 | 采 `JPA-09-003`：目录 `crates/collector-*`、包名 `jpa-collector-*`（⇒ **D-105**） |
| **C3** | 七态词表 | 采既有实现（证据质量）+ 新增 `SupportGrade` 五值由 `state + reason` **纯函数投影**承载支持度；唯一出处 **`JPA-ADR-008`**（⇒ **D-106**） |

## 1. 交付基线（易变数唯一权威）

| 项 | 值 | 证据 |
|---|---|---|
| **唯一权威门禁轮** | `docs/reports/evidence/20261205T044450Z/`：`scripts/quality-gate.sh --offline --fuzz --baseline`，**37 步 = 29 PASS + 8 PASS(CONDITIONAL) + 0 FAIL + 0 SKIPPED**（复算式 `grep -cE '^[0-9]{2}[a-z]?-[a-z0-9-]+=' summary.txt` → **37**；`=PASS(CONDITIONAL)` → **8**；非 CONDITIONAL → **29**；`=(FAIL\|SKIPPED\|DEFERRED\|ERROR)` → **0**）。8 个 CONDITIONAL 步 = `16-poc-03` / `21` / `21b` / `22` / `22b` / `25-poc-12` / **`27-poc-13`** / **`30-live-smoke`**；P7 新增 7 步全部到位（`26-bridge-build=PASS` / `27-poc-13=CONDITIONAL` / `27b=PASS` / `28-poc-14=PASS` / `28b=PASS` / `29-poc-18=PASS` / `30-live-smoke=CONDITIONAL`）；`20-fuzz-smoke=PASS`（七目标）、`15-redact-scan=PASS`；时效三行 `latest_code_mtime=1796445672` < `archive_started=1796445890` + `src_digest=cf56fedfbc16aad7` → **`证据时效=FRESH`、`结论=PASS`** | 该轮 `summary.txt` + `index.md` + 逐 step log |
| 门禁轮 Git 状态 | HEAD = **`8194a7f`**（main，Stage 9.1c/9.2-diagnostics）；轮次时刻工作树含 Stage 9.3~9.10 的 POC-18 / fuzz / 文档件 / §9 复算未提交，随本收尾 commit 一并落盘（⇒ 计划 §Stage 9.10 提交节奏；实际 commit 数对账见 §5.1 第 4 条） | 同轮 `summary.txt`「Git 提交」「工作树状态」两行 |
| 工具链 | rustc **1.99.1** (58cf8f9c3) / cargo 1.99.1 / clippy 0.1.99，全程 `--offline` | 同轮 `summary.txt` 头部 |
| **主机口径（两件事，不得混用）** | 门禁 `summary.txt` 自述 **`Darwin 25.6.0 arm64`**（`uname -r` 内核版本）；产品版本 `sw_vers -productVersion` = **`26.7.3`**。本报告一律同时写两者 | 同轮「主机」行 vs `sw_vers` |
| **测试总量（交付态）** | 主 workspace **3 493 passed / 139 个测试目标 / 7 ignored / 0 failed**；poc workspace **517 passed / 49 个测试目标 / 5 ignored / 0 failed**（P6 是 2 330 / 120 / 5 / 0 与 484 / 42 / 5 / 0）。按 §1.2 固定四式从同轮 `04-test.log` / `08-poc-test.log` 算出 | 同轮两份日志 |
| **逐 crate 归集** | P7 七个直接目标 lib passed：`jpa_collector_attach` **156**（attach 42 + capabilities 31 + thread_dump 31 + identity 23 + discovery 21 + transport 8）、`jpa_collector_core` lib **84**（bridge/lifecycle 各 19 + protocol 16 + budget/contract 各 15；另集成 `counters.rs` 5）、`jpa_collector_jmx` **156**（bridge 31 + metrics 31 + normalizer 30 + adapter 26 + sampling 24 + mbeans 9 + transport 5）、`jpa_collector_jfr` **167**（recording 72 + heap_dump 50 + policy_templates 23 + command 22）、`jpa_collector_otel` lib **97**（http 28 + receiver 22 + adapter 18 + artifact 12 + config 11 + signals 6；另集成 `otlp_surface.rs` 8）、`jpa_diagnostics` lib **395**（另集成 `safety_experiments.rs` 9 + `agent_protocol.rs` 8）、`jpa_application` lib **103**（P7 增量 report::monitoring 3 + report::diagnostics 3 + diagnostic_service 4）；`app-cli` 新增 `tests/online.rs` **21**；`jpa_domain` lib 内 P7 本体 capability 13 + metric 6 + diagnostic 6；`architecture_guard` 11 → **14**；`jpa_data_access` `entity_store.rs` 内 `wp_p7_*` 往返 **23** | 同轮 `04-test.log` 按 `Running … deps/<name>-<hash>` 段拆分 |
| workspace 成员 | **35 个 crate**（P6 的 28 + `collector-core` / `collector-jmx` / `collector-attach` / `collector-jfr` / `collector-otel` / `diagnostics` / `agent-jvmti`）；`Cargo.lock` 里全部 `jpa-*` 包 **`0.5.0`**（无半 bump） | `ls -d crates/*/ \| wc -l`；同轮「主 workspace」行 |
| **模型与存储接线增量（计划 Summary 逐条对账）** | ① crate 28 → **35** ✓；② `EntityMapping` 实现 **24 → 28**（Stage 2 落库 3 条 + Stage 5 `capability_profile` 1 条）✓；③ `DOMAIN_TABLES: [TableSpec; 49]` → **53** + `ALL_TABLES` 60 → **64**（`migration.rs` 两处 pinned assert 同步）✓；④ fuzz 目标 6 → **7**（新增 `parse_bridge_frame`）✓；⑤ 门禁步 30 → **37** ✓；⑥ `SupportGrade` 新枚举入 `enum_cardinality` / `serde_contract` + `JPA-ADR-008` 投影表 ✓ | `grep -n 'TableSpec; 53\|ALL_TABLES, 64' crates/storage/src/sqlite/migration.rs` |
| poc 成员 | **16 个**（P6 的 13 + **`poc-13-jvm-online`** / **`poc-14-diag-safety`** / **`poc-18-cross-platform`**） | `ls -d poc/poc-*/ \| wc -l`；同轮「poc 成员」行 |
| **体积（可复算）** | `git diff --numstat -M c0e88a7 -- crates fuzz tests poc`（基线 `c0e88a7` = P7 Stage 0 commit `26f2a0e^`，即 P6 收口）的 `.rs` 新增 **87 650 行**（`*/src/*.rs` **79 401** 含内联 `#[cfg(test)]` 测试模块、`*/tests/*.rs` **6 654**、余 **1 595** 为 `build.rs` + `fuzz/fuzz_targets/*.rs`）、删除 46 行 | 上述一条命令 |
| **fuzz 基线** | **七目标**（新增 `parse_bridge_frame`）各实跑 **131 ~ 154 s** 全 rc=0 / `deadly=0` / `unrecognized=0`；基线 **537 571** 次（jfr 1 460 / gc_log 3 099 / thread_dump 22 835 / profile 13 868 / hprof 61 365 / otel 43 632 / **bridge_frame 391 312**）；`artifacts` 差集 **0**；受控注入反证 rc=1 + `parse_bridge_frame.rs:71:39 index out of bounds` + `deadly signal` + 现场 31 B + 回滚 diff 0 行；clean 复跑 **507 587** runs（`-seed=20261205`）；语料 124 → **150 条 / 2 394 143 B**（bridge_frame 26）。**本轮零新崩溃** | `docs/reports/fuzz/P7-Fuzz-基线.md` §0/§4/§5/§6/§7（`fuzz/sessions/20261205-122635-p7-baseline/` 不入库） |
| **轮次副作用件（随收尾 commit 入库）** | 门禁整轮重跑覆写 `poc/reports/data/` 的 POC-02/04/05/06/07/08/10/11/15 console 与 JSON（变动是完成时刻、耗时、pid、实测抖动）；`13-baseline` 向 `docs/reports/baseline/{build-time,cli-latency,kernel-types}.csv` 追加本轮快照行；`docs/reports/evidence/index.md` 追加本归档条目。基线三臂无 perf 回归 | `git status --porcelain`；同轮 `13-baseline.log` 尾段 |

### 1.1 版本口径裁定（本节是「P7 对外是什么版本」的唯一出处）

**裁定：本轮不 bump、不宣布。`[workspace.package] version` 保持 `0.5.0`（`Cargo.toml` 即证据）。导航不翻转（O1）。** 与 P4/P5/P6 裁定 C 同构：P7 的可交付性由代码与证据承担——CLI 三组新命令（`jpa jvm list|capabilities|describe`、`jpa monitor sample|watch|replay`、`jpa diagnose ...`）真实可用、37 步门禁 PASS，而不是由版本号背书。**解锁条件（唯一）**：M3 收口轮宣布 1.0.0 后 P7 能力随版本发布且**同轮** nav 翻转；「版本 bump」与「导航翻转」不得只做一个（⇒ **D-91 / R-55** 族）。

### 1.2 计数口径（固定四式，逐字沿用 P3~P6 §1.2）

```bash
LOG=docs/reports/evidence/20261205T044450Z/04-test.log
grep -cE '^test [^ ].* ok$' "$LOG"                  # passed   → 3 493
grep -cE '^test [^ ].* FAILED$' "$LOG"              # failed   → 0
grep -c '^test result: ok' "$LOG"                   # 测试目标 → 139
awk '/^test result: ok\./{s+=$8} END{print s+0}' "$LOG"  # ignored → 7
```

**汇总行判据必须用 `^test result: ok\.`**（不是 `^test result:`）：后者会误命中 `result::artifact::tests::*` 一类**模块内单测名行**（本轮 `test result::...` 有 27 条，是测试名而非汇总行），用 `^test result: ok\.` 才恰得 **139** 个真汇总目标。poc workspace 同四式跑 `08-poc-test.log` → **517 / 0 / 49 / 5**。`awk` 取 `$8` 是 ignored（`$4` 是 passed、`$6` 是 failed，P3 踩过的坑沿用）。

**主 workspace `ignored = 7` 的构成**：P6 沿用 5 项（`a_key_budget_caps_the_peak_and_says_so`、`the_peak_follows_key_cardinality_and_not_the_sample_count`、`cli_end_to_end_latency_matches_the_recorded_baseline`、`kernel_type_operations_are_measured_and_written_to_csv`、`crates/kernel/src/procres.rs` doctest）+ **P7 新增 2 项 doctest**（`crates/diagnostics/src/probe/lifecycle.rs`、`crates/diagnostics/src/probe/selector.rs`）。**结论**：P7 新增 1 163 个用例（2 330 → 3 493）**没有靠 `#[ignore]` 藏任何一条真逻辑用例**，两个新增 ignored 都是文档示例 doctest，非可执行的反证。

## 2. 工作包一览（12 / 12 ACCEPTED（含 CONDITIONAL 上限），官方名取 `JPA-09-002` §12；台账 `docs/reports/JPA-P1-工作包台账.csv:74~85`）

| WP | 交付物与验收锚点 |
|---|---|
| WP-P7-001 JVM 发现 | `collector-attach/src/discovery.rs` **21** 例：多路枚举（ps × jcmd -l × /proc）逐路留测；「名字含 java 不等于 JVM」`a_name_that_merely_contains_java_is_never_confirmed`；分歧判 CONFLICTED 不静默择一；EACCES 才 PermissionDenied、其余不臆断（`a_different_owner_is_unknown_not_permission_denied`）⇒ **CONDITIONAL**（Linux /proc 臂 + JDK 11/17/25 未跑 ⇒ R-69） |
| WP-P7-002 能力探测 | `capabilities.rs` **31** 例：16 个 `CapabilityKind` 逐个出 §16.4 标签；容器臂不可得取 `ServiceNotRunning` 非「不支持」（D-113）；`SupportGrade` 投影表唯一出处 `JPA-ADR-008`；`capability_profile` **已落库**（`probe_source` 列，D-119 门槛 27→28 满足）⇒ **CONDITIONAL** |
| WP-P7-003 JMX 适配器 | `collector-jmx/src/{bridge,adapter}.rs` **57** 例：九标准 MBean + HotSpotDiagnostic 两臂读到点（POC-13 §8.2 §16.5 五条 PASS）；矛盾帧负载前拒收、续传批次声明位次；recycled pid 读前停会话（`a_recycled_pid_stops_the_session_before_any_read`）⇒ **CONDITIONAL**（JDK §16.3 五档只覆盖 21/8） |
| WP-P7-004 Attach 桥 | `collector-attach/src/{attach,identity,transport}.rs` **73** 例：两臂六操作往返（attach/detach/getAgent/getSystem/loadAgent/startLocal）；`AttachBridge.java` 两臂编译（门禁 `26-bridge-build` PASS）；五分量组四步归并 + §3.5 六条确认；DisableAttachMechanism 负例可归因 ⇒ **CONDITIONAL**（loadAgent 只到调用面、JDK 8 走 Rosetta） |
| WP-P7-005 JVM 实时指标 | `collector-jmx/src/{metrics,normalizer,sampling,mbeans}.rs` **94** 例：五族（Heap/GC/Thread/ClassLoading/CPU）实时点；不确定值读 UNKNOWN 有反证（`a_census_never_invents_zero_states`）；负计数器是 invalid 非记录；STALE 窗口内续展、超窗断线；背压满即丢整轮不排队 ⇒ **CONDITIONAL**（跨版本只 2 档） |
| WP-P7-006 实时监控界面（O2 CLI/headless 等价面） | **无 egui Widget**——`report::monitoring` **3** 例（三免责段前置任何计数）+ `app-cli/tests/online.rs` **21** 例黑盒（`jvm_capabilities_always_emits_the_full_16_item_profile`、无 JDK 干净报错不 panic、零 pid 是 usage error）⇒ **CONDITIONAL**（**O2 UI 不做，不得写成 UI 已交付**） |
| WP-P7-007 监控数据管理 | `data-access/entity_store.rs` P7 往返 **23** 例（`wp_p7_002_*` / `wp_p7_005_*`）：`DOMAIN_TABLES` 49 → **53**（+ `ALL_TABLES` 60 → 64）；三层 `RetentionPolicy` 值生产已接、不执行删除；缺失字段往返仍 NULL；丢弃计数与完整性分列（`dropped_counts_are_reported_separately_from_completeness`）⇒ **CONDITIONAL**（无真长跑清理臂） |
| WP-P7-008 在线 JFR Recording | `collector-jfr/src/{recording,policy_templates}.rs` **95** 例：jcmd JFR.start/check/dump/stop 四操作 + 七态生命周期 + chunk 交接；三档 × 八模板；超预算即拒即审；权限变更无来源被审计捕获 ⇒ **CONDITIONAL**（JDK 8u202 无 JFR 属实证臂） |
| WP-P7-009 Thread Dump 诊断 | `collector-attach/src/thread_dump.rs` **31** 例：jcmd `Thread.print` / `jstack -l` 双通道差分两臂实测；签名 `0101` ⇒ **D-156 推翻规范原文**（决定变量是 `-l` 不是工具）；缺段读 ABSENT 不读零；死目标是 gap 不是「另一通道也没数据」⇒ **CONDITIONAL**（F 臂开销入 POC-14 §9.6；JDK 11/17/25 与 Linux 未跑） |
| WP-P7-010 Heap Dump 诊断 | `collector-jfr/src/{heap_dump,command}.rs` **72** 例：授权→评估→执行→登记四段缺一即拒；`DumpModePolicy` 三态权限、高风险走双人默认；成功 echo 无 marker 时披露 stat 是唯一尺寸来源；原始 hprof 不进 git ⇒ **CONDITIONAL**（R-70 数据泄露；JDK 矩阵） |
| WP-P7-011 动态方法追踪 | `jpa_diagnostics` `probe/*` **47** + `planning/*` 18 + `api/*` 53 + `agent-jvmti`（`build.rs` 回调探测 + `jvmti_agent.c` 两臂编译 + dylib 导出实证）：activate/stop/remove 幂等；`agent_protocol.rs` **8** 例逐字节对账 C 源 ↔ receiver；JDK8 `do_stop` 去 join 化修 SIGSEGV ⇒ **CONDITIONAL**（O7 路线偏离 D-108；D/E 臂已跑，字节码重写不做） |
| WP-P7-012 生产安全控制 | `jpa_diagnostics` `policy/{security,authorization}.rs` **44** + `audit/probe_audit.rs` **34** 例：§4.8 八要素逐个接线，每要素一条故意违反判红反证；`safety_experiments.rs` **9** 例（§17.5 八项实验 + `the_eight_experiment_labels_are_all_pinned_by_a_real_test`）；组合根 `diagnostic_service.rs`（八要素闸门）⇒ **CONDITIONAL**（POC-14 §17.5 已跑，跨 JDK 未全） |

跨包件：Stage 9.1 CLI **三组新命令**（`app-cli/tests/online.rs` 21 例黑盒）+ Stage 9.2 报告两节（`application/src/report/{monitoring,diagnostics}.rs`，JSON + Markdown 三免责段前置）+ 组合根 `monitor_service.rs` / `diagnostic_service.rs` + 架构守护 14 例（roster 35）+ fuzz 第 7 目标 + Stage 9.3 POC-18 编译面矩阵，归属见矩阵 **§3.8** 对应行。

## 3. PoC 与裁定（O3 的 CONDITIONAL 执行面）

| PoC | 判定 | 依据 |
|---|---|---|
| **POC-13**（JVM 在线发现与连接，逐能力臂） | **PASS(CONDITIONAL)**（门禁 `27-poc-13=CONDITIONAL` + `27b=PASS` 防空跑） | JMX / Attach / Thread Dump / JFR 各臂在 JDK 21 arm64 + JDK 8 x86_64 两臂实测；JDK 11/17/25 与 Linux procfs 臂未跑（R-69）；CPU Profiler / JVMTI / ProcFs 剩余臂见 POC-13 §限制 |
| **POC-14**（诊断安全与开销，A~G 七臂） | **PASS**（门禁 `28-poc-14=PASS` + `28b=PASS`） | A/B JMX 两臂、C/G JFR+Heap、D/E JVMTI、F Thread Dump 开销逐臂真机；§17.5 八项安全实验 + 八要素反证判红；开销画像 `P7-诊断开销画像.md`（§17.6 实测为准） |
| **POC-18**（跨平台编译面矩阵） | **PASS**（门禁 `29-poc-18=PASS`） | `run-matrix.sh` 实测四态分类：**macOS 两臂 CHECK-PASS**、**Windows CHECK-BLOCKED**（libsqlite3-sys 的 cc-rs 缺 Windows C 工具链，非代码错误）、**两 Linux UNVERIFIED**（target 未装）。**不得把 BLOCKED/UNVERIFIED 读成跨平台通过**（⇒ R-69/R-72，见 POC-18 报告 §13 归入既有编号） |
| POC-01/02/06/07/08/11/15 | 沿用既有判定，本轮整轮重跑 | `--baseline` 使 `13-baseline` PASS；`14-console-sync` PASS 表明原始件与报告口径同步 |
| POC-05/10/12 侧 | **PASS(CONDITIONAL) 沿用** | `21/21b/22/22b/25` 本轮复跑 rc=2 判定表成立，限制披露不变 |
| ADR | **新建 `JPA-ADR-008`**（在线能力与证据状态口径） | C3 的 `SupportGrade` 投影表（49 格 + I1~I6 不变量）是本轮唯一跨系统选型落盘 |

## 4. M7 出口条件判定表（对照计划 Summary 与 `JPA-09-005 §4.8`）

| 出口条件 | 判定 | 证据 |
|---|---|---|
| 12 个 WP 全部交付 | **满足（库能力 + CLI 侧，全部 CONDITIONAL）** | §2 十二行 ACCEPTED（含 CONDITIONAL）；台账 12 行 `docs/reports/JPA-P1-工作包台账.csv:74~85` |
| 七 crate 建档 + 架构守护成员集合相等 | **满足** | workspace 35 crate；`architecture_guard` 14 例（roster 35 集合相等 + 新包禁边） |
| Bridge 进程监督 + 会话状态机 + 取消六径 | **满足** | `collector-core` lib 84（bridge Drop+reap+force_kill / lifecycle 六径）+ 集成 `counters.rs` 5 跨线程反证 |
| 三 PoC 出报告且 CONDITIONAL 未读成 PASS | **满足** | §3；门禁 8 个 CONDITIONAL 步如实标注，`结论=PASS` 不等于「每臂全绿」 |
| 生产安全八要素逐个接线 + 反证判红 | **满足** | `safety_experiments.rs` 9 例 + policy/security 25 + audit/probe_audit 34；故意违反必红 |
| OTLP/HTTP 接收（O4 解冻项，无 gRPC/TLS） | **满足（HTTP+JSON/protobuf 面）** | `collector-otel` lib 97 + `otlp_surface.rs` 8；不引 prost/tonic/opentelemetry |
| 门禁 `--offline --fuzz --baseline` 全绿 37 步 | **满足** | §1 权威门禁轮（结论=PASS / FRESH / `15-redact-scan=PASS`） |
| fuzz 第 7 目标 + 语料 + 基线文档 | **满足** | `P7-Fuzz-基线.md`；语料 150 条；`FUZZ_TARGETS` 七名集合相等进门禁；本轮零新崩溃 |
| CLI 三组命令 + 报告两节含三免责段 | **满足** | `online.rs` 21 例黑盒；`report/{monitoring,diagnostics}.rs` 前置免责 |
| desktop Monitor/Diagnostics 页与统一工作区 | **不适用** | O1/O2 冻结（⇒ D-91/D-109），属产品可见性轮 |
| JDK 11/17/25 与 Linux/Windows 运行面 | **不适用（环境不可得）** | 本机仅 2 臂 + macOS；逐条进 R-69/R-72，不得写「已兼容」 |
| 版本 1.4.0 / M7 发布 | **不适用** | §1.1 裁定：P7 记为 0.5.0 之上的在线能力增量，不对外发布 |

### 4.1 M7 结论

**PASS_WITH_LIMITATIONS（版本停 `0.5.0`，不对外发布）**。判据：12 工作包 ACCEPTED（含 CONDITIONAL 上限）、37 步权威门禁 PASS 且 FRESH、七目标 fuzz 零新崩溃 + 注入反证预言机有效、GAP-2（`JPA-07-009`）补齐 D-103 闭环。限制：(1) 交付面是**库能力 + CLI/headless**，Desktop Monitor/Diagnostics 页未做（O2，D-109）；(2) **一切在线面只在 macOS 实测**，JDK 矩阵仅 2/5 臂、Linux/Windows 运行面 UNVERIFIED（R-69/R-72）；(3) PoC 依赖项全部 CONDITIONAL，未因「门禁 PASS」升格为「跨平台已验」；(4) **JVMTI 只到 `javac -g` 方法事件、无字节码重写**（O7，D-108）；(5) **OTLP 无 gRPC/TLS、无 Metrics/Logs 信号**（O4/O1 边界）；(6) 性能列是口径与预算杠杆，非吞吐基准（R-68 不外推）。M7 ≠ 1.4.0 发布；完整语义须等 M3 收口轮宣布 1.0.0 并翻导航后才可主张。

### 4.2 未达成项（属下一轮，不得被读成本轮已完成）

1. **`CollectionSession` 落库映射**——架构上必须留 Stage 9 之后（**D-119** 挂账 P8）。
2. **`collector-profiler` / 字节码重写**——O6/O7 明确不做（⇒ D-107/D-108）。
3. **Desktop nav 翻转与在线页**——随 M3 收口轮（⇒ D-91/D-109/R-55）。
4. **JDK 11/17/25 与 Linux/Windows 运行面真机臂**——环境不可得（⇒ R-69），非代码缺失。
5. **在线面规模档 / 长跑清理实测**——本轮无吞吐与时延曲线（⇒ R-68，同 D-90 族）。

## 5. 偏差（编号池：本阶段 D **104~255**、PD **31~85**、R **66~73**；逐条住入口文档 §5/§6/§7）

| # | 偏差（代表性） | 处置 |
|---|---|---|
| **D-104** | C1：`diagnostics` 在 09-003 排 P8、在 09-005 排 P7，冲突 | 采 09-005 建所需面；09-003 `:1226` 走规范回写 |
| **D-106 / ADR-008** | C3：两套七态词表 | `SupportGrade` 五值由 `state+reason` 纯函数投影，不建第二套事实 |
| **D-109** | WP-P7-006 字面含 GUI | O2 裁 CLI/headless 等价面；台账该行写 CONDITIONAL（UI 未交付） |
| **D-156** | 规范原文说 Thread Dump 差分变量是「工具（jcmd vs jstack）」 | 两臂实测签名 `0101` 定因是 **`-l`** 不是工具，已推翻原文并就地回写 |
| **D-198** | `lifecycle.rs` 的 `stop(probe_id)` 原未接控制命令 | receiver 补 `CtlCommand::StopProbe` + 编码用例 + 接线 |
| **D-254 / D-255** | POC-18 是等价脚本非 cargo crate + 四态分类新增 UNVERIFIED/BLOCKED | 如实登记，BLOCKED（缺工具链）与 UNVERIFIED（target 未装）不得计 CHECK-PASS |

### 5.1 自审命中（定稿核对中命中并就地改）

1. **POC-18 报告 §13 原写「P7 风险从 R-74 起」**——风险表主表止于 R-65、入口文档 §7 已定号 R-66~R-73，**不存在 R-74**。已改为「本实验不新开风险号，归入既有 R-69/R-72」（跨平台假绿→R-72、cfg 分叉/Linux→R-69、JVM 矩阵→R-69）。
2. **四式汇总行判据**——`grep '^test result:'` 会误命中 `result::artifact::tests::*` 的模块单测名行（27 条），必须 `'^test result: ok\.'` 才得 139 目标；§1.2 已写明该陷阱。
3. **终审计脚本断言自身缺陷**——初版把 JPA-07-009 首版节数、`impl Drop`（实为 `impl<S: Supervised> Drop for`）、matrix 计数（汇总块重复 RESULT 行）写错致虚 FAIL，逐条回代码改准（matrix 改存在性判据），**审计件可信度上限就是审计命令的正确性**。
4. **提交节奏对账（如实记，不改写历史）**——定稿核对时本行原写「⇒ §O8 收尾单 commit」，但 §0 只裁到 **O1~O7**、不存在 O8（**D-53** 教训「节号不得写死/不得指向空节」），已改指计划 §Stage 9.10。计划 §Stage 9.10 预估「11 个 commit」且「收尾用 `--amend`」；实际 Stage 9.1+9.2 按 jvm / monitoring / diagnostics 三组各自「编译 + 测试 + clippy + fmt」通过后分笔提交（`7c1bf28` / `bb48024` / `8194a7f`），收尾未 `--amend` 而是另落新 commit——全阶段共 **13** 个 commit。分笔与不 amend 都是「不把不同 scope 揉进一笔、不 amend 覆盖权威门禁轮当时的件头」的正当选择；commit 数属**节奏估算**而非内容交付项，故仅记此对账、**不追加新偏差号**。

## 6. 证据索引

| 证据 | 路径 |
|---|---|
| 唯一权威门禁轮（37 步） | `docs/reports/evidence/20261205T044450Z/`（逐 step log + `summary.txt` + `index.md` + `baseline/` 快照） |
| 逐条完成度终审计（只读） | `docs/reports/evidence/POST-DOCS-VERIFY-P7R9-final-audit.txt`（生成件 `.scratch/p7-final-audit.sh`）：**FAIL=0**，按 Stage 0~9 + Assumptions 分组逐项打印「期望/实测」可手工复算；件头 `HEAD` 停在权威门禁轮当时的 commit（收尾另落新 commit、非 amend），非证据丢失 |
| Fuzz 基线报告 | `docs/reports/fuzz/P7-Fuzz-基线.md`（session `20261205-122635-p7-baseline` 与 `.scratch/` 驱动件不入库） |
| 追溯矩阵 | `docs/reports/JPA-P0-003-追溯矩阵.md` **§3.8**（12 WP + collector-otel + domain + fuzz + arch 行，用例名逐个 grep 命中 `fn`，107 候选 0 缺失；§4 第 11 条记 P7 节号与核验） |
| 台账 / 风险 | `docs/reports/JPA-P1-工作包台账.csv`（WP-P7 十二行 ACCEPTED 含 CONDITIONAL）· `docs/reports/JPA-P0-技术风险登记表.md`（主表 65 → **73**，R-66~R-73） |
| 入口判定 / ADR / 规范 | `docs/reports/JPA-P7-入口门禁判定与合规偏差.md`（O1~O7 + C1~C3 + D-104~255 + PD-31~85 + R-66~73）· `docs/adr/JPA-ADR-008-在线能力与证据状态口径.md` · `docs/JPA-07-009 测试与质量保障规范.md`（GAP-2 补齐） |
| PoC 报告与原始件 | `poc/reports/POC-13-实验报告.md` · `POC-14-实验报告.md`（§9.9 D/E 臂）· `POC-18-实验报告.md`（§13）+ `poc/reports/data/poc-18/matrix.log` + `docs/reports/baseline/P7-诊断开销画像.md` |
| 门禁脚本与增量 | `scripts/quality-gate.sh`（`FUZZ_TARGETS` 七目标 + 集合相等）· `scripts/verify-increment.sh` **P7R9**（收尾前增量复验，基线取权威轮 `04-test.log`，判 FRESH / EQUIVALENT） |

## 7. 纪律偏差（代表性；PD-31~PD-85 全量住入口文档 §6）

| # | 纪律偏差 | 教训 |
|---|---|---|
| **PD-79 / PD-80** | 门禁 `src_digest` 只含 `*/src/*.rs`，`tests/` 改动不可见（P6 PD-29 同族） | 时效自检不是兜底，真正兜底是逐臂命令；收尾 commit 前对 `tests/` 改动单独跑 `cargo test` |
| **PD-85** | 门禁 step 28 的 `--out` 用相对 `RUN_DIR`，被子进程（`cargo run --manifest-path poc/Cargo.toml`）的 CWD=`poc/` 劫持，POC-14 E-arm-lite 副产物（含 `TraceTarget.class`）散进新树 `poc/docs/`，并被一次宽口径 `git add` 捎带进 index（`.class` 依 D-222 不入库；`.tmp-monitor/` 同族即 PD-81） | step 28 改绝对 `"$ROOT/${RUN_DIR}/..."`；`.gitignore` 补 `poc/docs/` + `.tmp-monitor/`；收尾 commit 只显式列路径并 `git rm --cached` 剔除二者；权威轮 `28-poc-14.log` 仍是 E-arm-lite 实跑的合法见证（落点不影响步判定与 `src_digest`），故不重跑整轮 |
| **PD-26**（沿用核对） | commit 日期不得写成未来日 | 本轮所有 commit / 归档日期实测 `2026-12-05`（`date -u` 校准），非沿用系统名义日期 |
| **PD-25**（同族复命中） | PoC 分母必须来自代码 / 实测 | POC-18 四态以 `matrix.log` 实跑行为准，Windows/Linux 不猜；`jfr-arms.sh` 全件脱敏 + 收尸轮询 rc=0 |

## 8. 本轮没有做、不得被读成已做的事

1. **UI / Desktop 未交付**：`nav.rs` 的 `View` 仍三项，Monitor / Diagnostics 未翻转为可点页；WP-P7-006 只有 CLI/headless 等价面 + 库能力（O2，D-109）。
2. **一切在线面只在 macOS 实测**：POC-13/14 与门禁 `26/27/30` 全部本机 Darwin arm64 + Rosetta x86_64；**两个 Linux 臂 UNVERIFIED、Windows 编译面 CHECK-BLOCKED**（POC-18 实证，不得读成跨平台通过 → R-69/R-72）。
3. **JDK 矩阵仅 2/5 臂**（Temurin 21 arm64 + Oracle 8u202 x86_64），JDK 11/17/25 与容器臂未实采（R-69）；POC 依赖项台账最高 CONDITIONAL。
4. **`CollectionSession` 落库未做**（D-119 挂账 P8）。
5. **`collector-profiler` / 字节码重写未建**（O6/O7 明确不做）。
6. **OTLP 无 gRPC / 无 TLS、无 Metrics/Logs 信号**（仅 HTTP + JSON/protobuf 解码面，O4 解冻范围到此为止）。
7. **性能列是口径与预算杠杆，不是吞吐/时延基准**（无规模档实测，R-68 不外推）。
8. **`report` 仍是 `application` 子模块非独立 crate**（D-60 沿用）；**版本停 0.5.0 未 bump**（§1.1）。
