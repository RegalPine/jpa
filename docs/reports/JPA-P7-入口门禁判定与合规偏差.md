# JPA-P7 入口门禁判定与合规偏差

- **轮次**：P7（在线监控与运行时诊断 / M7）Stage 0
- **日期**：2026-12-04（UTC 实测 `2026-12-04T01:15Z`；沿用 P6 **PD-26** 纪律，文档日期取命令实测，不由「上一轮 +1」推得）
- **入口现场**：HEAD `c0e88a7`（P6 收口 commit），工作树在本轮改动前 0 项；P6 终审计 **109/109 PASS**；workspace **28 crate**、`version = 0.5.0`（`Cargo.toml:13`）
- **编号池起点（实测推得，防撞号）**：合规偏差 **D-104 起**、纪律偏差 **PD-31 起**、技术风险 **R-66 起**、ADR **JPA-ADR-008**、golden **GD-P30 起**、用例 **TC-WP-P7-001~012**（函数名一律四位 `wp_p7_0NN_*`）
- **结构依据**：沿用 P4/P5/P6 入口文档节序（§0 裁定 / §1 达成度核对 / §2 缺项判定 / §3 PoC 门禁 / §4 环境事实 / §5 偏差 / §6 纪律偏差 / §7 风险 / §8 出口门 / §9 复算命令）

---

## 0. 关键裁定（O1~O7，本节是七条口径的唯一落盘处）

| # | 口径 | 内容 | 落码处 |
|---|---|---|---|
| **O1** | **版本与可见性冻结（第四次沿用）** | `[workspace.package] version` 保持 **`0.5.0`**：不 bump 1.4.0、不宣布 M7 对外发布。`crates/app-desktop/src/nav.rs` 的 `View` 仍只 `{Overview, Tasks, Settings}`，P7 新增的 Monitor / Diagnostics 面保持 `Reserved` | 解锁条件不变：M3 收口轮宣布 1.0.0 后**同轮** bump + nav 翻转（D-91 / R-55 族） |
| **O2** | **WP-P7-006 不做 UI** | 按 O1 冻结裁为：交付 **CLI/headless 等价面**（`jpa jvm list\|capabilities`、`jpa monitor sample\|watch`、`jpa diagnose ...`）+ `visualization` 侧只补**指标时序数据模型与降采样纯函数**（无 egui Widget，遵 `JPA-09-003:681`「可视化数据模型不应直接依赖 egui Widget」） | Stage 8/9；偏差 **D-109** |
| **O3** | **PoC 门禁改 CONDITIONAL**（用户 2026-12-04 选定） | `JPA-09-004 §24.4` 的 POC-13/14/18 **不做成 Stage 0 硬前置**，改为随各 Stage 附带补验：POC-13 逐能力臂在 Stage 4/5/6 各交付时补，POC-14 的 A~G 七臂按诊断方式分散到 Stage 4~7，POC-18 在 Stage 9 收口前补。**硬纪律：每份 PoC 报告未出之前，对应 WP 的台账状态最高只能写 `CONDITIONAL`，不得写 `ACCEPTED`**；缺测臂（JDK 11/17/25、Linux/Windows 运行面）逐条进风险表，不得写「已兼容」 | §3 门禁表；偏差 **D-110** |
| **O4** | **零新增外部依赖 + 自研 Bridge 协议** | 延续 P6 O3：不引 `tonic`/`prost`/`opentelemetry-proto`/`hyper`/`axum`；Java 侧无第三方库，JSON 读写自研。IPC 采 `JPA-03-002 §15.5` 的**版本化 JSON Lines**（请求一行 / 响应一行 / 心跳一行） | Stage 3 `protocol.rs` |
| **O5** | **补 GAP-2** | Stage 0.1 新建 `docs/JPA-07-009 测试与质量保障规范.md`，六节定稿 + 三节「占位 + 归属轮次」 | §2；已落地 |
| **O6** | **`collector-profiler` 不建档** | §4.8 字面是「视 POC-13 结论纳入」；POC-13 的该臂结论已可预判（async-profiler 与 perf 离线不可得、`dtrace` 受 SIP 限制，§4 实测）⇒ CPU Sampling 走 JFR `jdk.ExecutionSample` + `settings=profile`，Wall-clock 走 Thread Dump 多快照差分 | 偏差 **D-107** |
| **O7** | **JVMTI 路线 + 规范回写**（用户选定） | WP-P7-011 后端为 **Rust/C 胶水的 JVMTI agent**（`cc` 编译成 cdylib），经 `Agent_OnAttach` 装载；只追 `javac -g` 编译的类，无 debug info 者显式 `UNSUPPORTED`。`JPA-05-002 §19.2` 假设的「Java Agent + bytecode-transformer」在无 ASM/ByteBuddy 环境下做不到方法级回调 ⇒ 登记偏差并走规范回写；§19.1 的 Rust 模块节序与 §19.3 的三 trait **逐字对齐** | 偏差 **D-108** |

### 0.3 三处计划内部冲突的裁定（不得留到实施时临场猜）

| # | 冲突 | 两侧原文 | 裁定 | 后果 |
|---|---|---|---|---|
| **C1** | `diagnostics` 归 P7 还是 P8 | `JPA-09-003:1225` 把 P7 排为 4 个 collector、`:1226` 把 `diagnostics` 排 P8；`JPA-09-005 §4.8` 把 WP-P7-009~012（Thread/Heap Dump、方法追踪、安全控制）排 P7 | **采 09-005**：P7 建 `crates/diagnostics` 的**所需面**（授权/预算/审计/停止/生命周期），P8 只做「异常检测、根因排序、Agent 自动化诊断」的充实 | 09-003 的 `:1226` 行走规范回写；偏差 **D-104** |
| **C2** | collector 包名 | `JPA-07-001:408/451` 画单一 `jpa-collector`；`JPA-09-003 §4.4` 画 `jpa-collector-*` 分 crate | **采 09-003**（P5 **D-78** 同法）：目录 `crates/collector-*`，包名 `jpa-collector-*` | 07-001 两处画图走规范回写；偏差 **D-105** |
| **C3** | 七态词表 | `JPA-09-004 §16.4` 的七态是**支持度**分级；`JPA-ADR-003 D3` 的七态是**证据质量**分级，且 `domain::capability` 已落地为后者 + `UnavailableReason` | **采既有实现**：`CapabilityEntry{state, reason}` 承载质量语义，新增 **`SupportGrade` 五值**承载 §16.4 语义（由 `state + reason` **纯函数投影**，不建第二套事实）；PoC 报告的七态表由投影**生成** | 唯一出处是 **`JPA-ADR-008`（本 Stage 新建，含 49 格投影表与 I1~I6 不变量）**；偏差 **D-106** |

---

## 1. M6 达成度核对（读 `JPA-P6-首轮交付物清单 §4.1~4.2`，逐条给「P7 已接 / 未接」）

P6 结论是 **PASS_WITH_LIMITATIONS（版本停 0.5.0）**，限制五条 + 未达成五项。逐条对账：

| 来源 | P6 原文要点 | P7 是否接手 | 接手处 |
|---|---|---|---|
| §4.1 限制 (1) | 交付面是库能力 + 离线接入，Desktop 五页全 `Reserved`，「CLI 可见而 GUI 不可读」不自洽**第三次扩大**（D-91 / R-55） | **不接**（O1 冻结）⇒ 第四次扩大，P7 清单必须如实写 | Stage 9 §9.1 + P7 清单 §4.2 |
| §4.1 限制 (2) | OTLP 只有 Trace 信号，Metrics / Logs 显式 Unsupported（D-94） | **部分接**：Stage 8 只交 OTLP/**HTTP** 接收面（字节落地不解码），Metrics / Logs 仍显式 Unsupported | Stage 8；偏差 **D-111** |
| §4.1 限制 (3) | 规模档实测未做，性能列给的是口径与预算杠杆 | **接**：`collector-core::budget` + `sampling.rs` 是在线侧的第一次真实预算接线 | Stage 3 / 4 |
| §4.1 限制 (4) | 跨域结论建立在自产导出器夹具上（D-96 / R-57 / R-63） | **不接**（P7 不重跑 POC-12）；但 P7 的 OTLP 接收面复用同批夹具，故 R-57 的「真实 SDK 产物」限制顺延并继续在 P7 清单披露 | P7 清单 §4.2 |
| §4.1 限制 (5) | 虚拟线程只有 JDK 21 双路径实测，JDK 25 臂不可测（D-97 / R-60） | **接一部分**：Stage 5 的 Thread Dump 双通道在 JDK 21 上有 `jcmd` 虚拟线程标记实测臂；**JDK 25 仍不可测**（§4 环境事实）⇒ 进风险表 **R-69** | Stage 5 |
| §4.2 第 1 条 | **`collector-otel` 与一切在线 OTLP 接收**随 P7 在线门禁（⇒ D-92） | **接**（Stage 8 建档 `jpa-collector-otel`；用户 2026-12-04 明确勾选「本轮建档」） | Stage 8 |
| §4.2 第 2 条 | OTLP Metrics / Logs 信号解码未排期 | **不接**（`JPA-02-009` 本体 WP 不在 P7 范围） | P7 清单「本轮没有做」 |
| §4.2 第 3 条 | 产品侧规模实测基准（沿用 P5 D-90） | **部分接**：在线侧开销画像 POC-14 A~G 是本轮新增的真实测量面；离线批量侧仍不新建（不重跑 POC-08，避免覆写 P6 引用的原始数据） | Stage 4~7 + `docs/reports/baseline/P7-诊断开销画像.md` |
| §4.2 第 4 条 | Desktop nav 翻转与统一关联工作区随 M3 收口轮 | **不接**（O1） | P7 清单「本轮没有做」 |
| §4.2 第 5 条 | 真实 OTel SDK 产物复跑，纪律「只换夹具不换阈值」 | **纪律接手**：P7 的开销阈值同样**先定后测**（O3 硬约束，R-72） | §6 PD 族 + R-72 |

**结论**：P6 的五项未达成里，P7 实际接手 2 项（§4.2 第 1、3 条的部分面），其余 3 项按 O1 冻结或超出 P7 范围。**不存在「P6 说留给 P7 而 P7 又推给下一轮」的悬空项**——每一项在 P7 清单里都要有落点或明确的「不做」声明。

---

## 2. GAP-2 补齐判定（Stage 0.1 封锁点）

### 2.1 机械可检面

| 判据 | 复算方式 | 结果 |
|---|---|---|
| 文件存在且文件名与编号一致 | `ls docs \| grep 07-009` | `JPA-07-009 测试与质量保障规范.md` |
| 文件头自述编号是 `JPA-07-009`（F-01 的教训：04-007 曾自述 04-006） | 读第 1~3 行 | **通过**（`# JPA-07-009 测试与质量保障规范` + `- **规范编号**：JPA-07-009`） |
| 正文非占位 | `wc -l` | **451 行** |
| 六节定稿 + 三节占位且写明归属轮次，无空白节 | §2~§10 定稿；§11 Rust 模块设计 / §12 CI 矩阵 / §13 历史迁移各含「归属轮次」行 | **通过** |
| 不与既有引用方冲突 | 逐节回指 `JPA-07-001:72/1311`、`JPA-07-003:1497`、`JPA-07-008:1604`、`JPA-08-003:112`、`JPA-08-006:12`、`JPA-P0-001:21` | **通过**（§14 关系表逐条列出） |
| `JPA-07-010 §1101` 的引用出口有落点 | 该规范 §9 发布门禁七条判据 | **通过** |

### 2.2 定稿面 vs 占位面（诚实切分）

- **定稿六节**：质量体系分层（十层 L1~L10）/ 用例编号与命名（含四位号律与可 grep 律）/ 门禁步骤与退出码 / 回归与豁免 / 证据归档 / 度量口径（固定四式）。
- **占位三节**：Rust 模块设计（归 P9 后工程治理轮）、CI 矩阵（归 M3 收口轮，并写明 `ci.yml` 三平台 matrix 自始未执行故不得作证据）、历史迁移（归 M3 收口轮）。
- **连带闭环**：`JPA-P0-001` 的 **F-02 / GAP-2** 转「已补齐」（并校正该报告 §1 系列表 / 合计行 / §3 引用关系 / mermaid 图四处 P6 补 GAP-1 时漏改的历史账 ⇒ **PD-31**）；追溯矩阵 §4 第 5 条临时口径解除；风险表 **R-12 整行转已闭环**；P6 清单 §5.3 第 9 条与 **D-103 就地追加闭环指向（只追加不改写历史判定）**。
- **逾期事实保留**：GAP-2 原计划时点「P2 结束前」，实际补齐在 P7 Stage 0.1，**逾期 P3/P4/P5/P6 四个里程碑**——不因闭环而从文档里抹掉。

### 2.3 WP-P7-001~012 转 READY 的条件

GAP-2 属**门禁规范**缺项而非某个 WP 的输入缺项，因此它的闭环解除的是「M3 发布门禁条款无定义出处」这一条全局封锁，**不构成任何单个 WP 的 READY 前置**。12 个 WP 的 READY 前置是 §3 的 PoC CONDITIONAL 表 + §0.3 三处冲突裁定（均已在本 Stage 落盘）。

---

## 3. 三项 PoC 的 CONDITIONAL 门禁表（O3 的执行面）

`JPA-09-004 §24.4` 原文要求：进入 P7 前须完成 **POC-02 + POC-13 + POC-14 + POC-18**，且 POC-14 同时属 §24.1 架构门禁（T0）。现状：**POC-02 已完成（PASS_WITH_LIMITATIONS）**，**POC-13/14/18 从未执行**（`poc/` 只有 01~12、15，无 `poc-13-jvm-online/`、`poc-14-diag-safety/`、`poc-18-cross-platform/`）。按 O3 改判为后置补验，逐 WP 钉住「缺哪条臂就停在哪个状态」：

| WP | 官方名（`JPA-09-002 §12`） | 需要的 PoC 臂 | 补验 Stage | 报告未出时的上限 | 转 ACCEPTED 的附加条件 |
|---|---|---|---|---|---|
| WP-P7-001 | JVM Process Discovery | POC-13 §16.2 臂 1（Discovery） | Stage 5 | **CONDITIONAL** | JDK 21 arm64 + 8 x86_64 两臂均有 §16.4 表行；缺 11/17/25 走 R-69 披露 |
| WP-P7-002 | JVM Capability Detection | POC-13 臂 8（Capability Detection） | Stage 5 | **CONDITIONAL** | 16 个 `CapabilityKind` **逐个**出标签；容器臂记 §16.4 UNAVAILABLE 不得跳过（R-18 族） |
| WP-P7-003 | JMX Adapter | POC-13 臂 2（JMX） | Stage 4 | **CONDITIONAL** | 九标准 MBean + HotSpotDiagnostic 在位；两 JDK 臂属性可得性对照 |
| WP-P7-004 | Attach Adapter | POC-13 臂 4（Attach） | Stage 5 | **CONDITIONAL** | `DisableAttachMechanism` 负例进 §16.4；跨架构臂单列（R-69） |
| WP-P7-005 | JVM 实时指标 | POC-14 **B 臂**（低开销监控） | Stage 4 | **CONDITIONAL** | 开销数字进画像文档且阈值是先定的（R-72） |
| WP-P7-006 | 实时监控界面 | 无 PoC（按 O2 裁为 CLI/headless + 数据模型） | Stage 9 | **CONDITIONAL** | 无 PoC 依赖，但 O2 的 UI 不做必须落 P7 清单「不做」节；不得因「有 CLI」写成 UI 已交付 |
| WP-P7-007 | 监控数据管理 | POC-14 B 臂的留存/降采样副产数据 | Stage 4 | **CONDITIONAL** | 复用 `storage::lifecycle::retention` 的反证用例（不建第二套清理） |
| WP-P7-008 | 在线 JFR Recording | POC-13 臂 3（JFR Recording）+ POC-14 **C 臂** | Stage 6 | **CONDITIONAL** | JDK 8u202 无 JFR 的臂必须出 `UNSUPPORTED` + 真实原因串（§16.4 实证，非失败） |
| WP-P7-009 | Thread Dump 诊断 | POC-13 臂 5（Thread Dump）+ POC-14 **F 臂** | Stage 5 | **CONDITIONAL** | 双通道差分（`jcmd Thread.print` vs `jstack -l`）落进 §16.4 表 |
| WP-P7-010 | Heap Dump 诊断 | POC-13 臂 6（Heap Dump）+ POC-14 **G 臂** | Stage 6 | **CONDITIONAL** | 四段缺一即拒的用例 + 原始 hprof 不进 git（R-70） |
| WP-P7-011 | 动态方法追踪 | POC-13 臂 7（CPU Profiler，按 O6 转为「不做」并披露）+ POC-14 **D/E 臂** | Stage 7 | **CONDITIONAL** | 装载失败可恢复且**目标 JVM 存活**是硬条件；无 `-g` 类判 `UNSUPPORTED` 不得伪造事件 |
| WP-P7-012 | 生产安全控制 | POC-14 §17.5 八项安全实验 | Stage 7 | **CONDITIONAL** | 八要素每要素一条「故意违反必须判红」反证（`JPA-07-009 §4.3` 第六行） |

**收口规则**：Stage 9 权威门禁轮之后，任一 WP 若其 PoC 报告仍缺臂，则**台账停在 `CONDITIONAL` 并进清单 §4.2 未达成项**，不得为了「12/12 ACCEPTED」的观感而把 POC 报告拆成半成品凑数。P7 的验收口径与 P6 一致：**PASS_WITH_LIMITATIONS 是里程碑判定，不是发布判定**（`JPA-07-009 §9` 明确「未达第 1 条不得发布」）。

---

## 4. 环境事实与不可得清单（2026-12-04 当轮实测，非沿用上一轮）

### 4.1 可得

| 项 | 实测值 | 用途 |
|---|---|---|
| JDK | **Temurin 21.0.13.1 arm64**（`/Library/Java/JavaVirtualMachines/temurin-21.jdk`）；**Oracle Java SE 8 1.8.0_202 x86_64**；另有 **1.8.202.08 x86_64 Applet Plugin JRE**（`java_home -V` 列 3 个 JVM 条目，但 `/Library/Java/JavaVirtualMachines/` 下只有前两个目录） | POC-13 的 21 臂 / 8 臂；JDK 8 无 JFR（8u262 之前）正是 §16.4 的实证素材 |
| JDK 8 `lib/tools.jar` | 存在（`com.sun.tools.attach`） | Stage 5 `AttachBridge` 的 JDK 8 classpath 臂 |
| JDK 21 attach | 无 tools.jar，有 `jdk.attach` 模块 + `libattach.dylib` / `libinstrument.dylib` | Stage 5 的模块路径臂 |
| `include/jvmti.h` + `include/darwin/jni_md.h` | **两臂均在位** | Stage 7 `agent-jvmti` 的 C 胶水编译面 |
| `cc` / `clang` / `make` | 在位（`cc 1.2.57` 在 workspace deps） | 同上 |
| Rosetta | 可用（`arch -x86_64` 已实测能跑 x86_64 JDK） | JDK 8 臂 |
| rustup targets | `aarch64-apple-darwin` / `x86_64-apple-darwin` / `x86_64-pc-windows-msvc` / `wasm32-unknown-unknown` | POC-18 编译面矩阵（21 arm64 + x86_64 实跑，msvc 只 `cargo check --offline`） |
| 离线 registry cache | `serde_json`、`tempfile`、`cc`、`libc`、`mio 1.2.x`、`socket2 0.6.x`、`signal-hook-registry 1.4.8` | Stage 1~8 的全部新增依赖面（**零新增外部 crate**，只可能新增 feature） |
| `dtrace` | `/usr/sbin/dtrace` 存在但受 SIP 限制 | 不作为 profiler 替代手段（O6） |

### 4.2 不可得（逐条进风险表，不得写成「已兼容」或「不支持」）

| 项 | 实测 | 影响面 | 处置 |
|---|---|---|---|
| **JDK 11 / 17 / 25** | `java_home -V` 只有 21 + 8 两档 | §4.8 出口 DoD「连接 8/11/17/21/25 HotSpot」只能交 2/5 | R-69；POC-13 表按「未测」逐行标注；P7 清单不得写「兼容 5 个版本」 |
| **Linux target** | `rustup target list --installed` 无 `*-linux-*`，且无网 | POC-18 的 Linux 列、`ProcFsInspection` 能力臂 | R-69；Linux 臂记「未验证」，`ProcFsInspection` 落 §16.4 **UNSUPPORTED 是不对的**——平台结构性缺失应落 `UNSUPPORTED`（`NotSupportedOnPlatform`），而「未验证」不落 `SupportGrade`，只落报告的矩阵空格（ADR-008 §5.3） |
| **async-profiler / perf** | 均不存在 | O6：不建 `collector-profiler`；POC-13 §16.2 的 CPU Profiler 臂 | D-107 + R-68；CPU 采样走 JFR profile 模板，Wall-clock 走 Thread Dump 差分 |
| **Docker daemon** | `docker info` 非 0（未运行） | 容器维度（`ContainerAwareness`）、POC-18 容器臂 | Stage 5 落 **§16.4 UNAVAILABLE**，`UnavailableReason` 用既有 **`ServiceNotRunning`**（计划文字写的 `EnvironmentRestricted` 在代码里不存在 ⇒ **D-113**）；R-18 沿用 |
| **网络** | 全程无网，一切 cargo 命令 `--offline` | 任何新依赖、CI 三平台 matrix | O4；`ci.yml` 未执行故不得作证据（`JPA-07-009 §12`） |
| `timeout` 命令 | macOS 无 | 在线臂的超时控制 | 超时逻辑一律放 Rust 侧（Stage 3 `budget`/`lifecycle`），不在 shell 里赌 |
| `/usr/libexec/java_home -v N` 回退 | 已实测存在错误回退 | Bridge 的 java 定位 | Stage 3 `bridge.rs` 必须 `"$java" -version` 实校 major（`JPA-07-009 §8.3`） |

---

## 5. 合规偏差登记（**D-104 起**）

| 编号 | 偏差（计划/规范原文 → 本轮做法） | 裁定与证据 |
|---|---|---|
| **D-104** | `JPA-09-003:1226` 把 `jpa-diagnostics` 排 **P8**，而 `JPA-09-005 §4.8` 把 WP-P7-009~012 排 **P7** | 采 09-005（§0.3 C1）：P7 建 `crates/diagnostics` 所需面，P8 只充实分析类。09-003 的 `:1226` 行走规范回写（改文档不改实现，同 P6 **D-101** 方向） |
| **D-105** | `JPA-07-001:408/451` 画的是单一 `jpa-collector` crate | 采 `JPA-09-003 §4.4` 的 `jpa-collector-*` 分 crate（§0.3 C2，P5 **D-78** 同法）。07-001 两处走规范回写 |
| **D-106** | `JPA-09-004 §16.4` 字面要求「每项能力输出七态」，若照字面建枚举即与已落地的 `CapabilityState` 构成两套事实 | 采投影方案（§0.3 C3）：新增 5 值 `SupportGrade`，§16.4 七态标签由 `(state, reason)` 投影**生成**。唯一出处 **`JPA-ADR-008`**；该规范原文不改（投影是对它的**满足方式**而非偏离），但需在 §16.4 后补一句「标签由 ADR-008 投影生成」⇒ 规范回写一条 |
| **D-107** | `JPA-09-005 §4.8` 的 profiler 路线在 P7 无对应 crate | O6：不建 `collector-profiler`。依据是 §4.2 的当轮实测（async-profiler/perf 不存在、dtrace 受 SIP），非「偷懒」；若未来获得工具，开 `collector-profiler` 属 P8+ 增量 |
| **D-108** | `JPA-05-002 §19.2` 的 Java Agent 模块树（`bytecode-transformer` / `class-matcher` / `transformer-manager`）**在无 ASM/ByteBuddy 的离线环境下做不到方法级回调** | 改走 **JVMTI C 胶水**（O7）：`crates/agent-jvmti` 由 `cc` 编译 cdylib，`Agent_OnAttach` 装载，`SetEventNotificationMode` 的 Method Entry/Exit + 环形缓冲。**只追 `javac -g` 类**，无 debug info 者显式 `UNSUPPORTED`。§19.2 走规范回写（该假设需在原文后追加「离线无字节码库环境下的等价实现路径」一段）；Rust 侧不手写 `JvmtiEnv` 函数表（R-66） |
| **D-109** | `JPA-09-002 §12` 的 WP-P7-006「实时监控界面（指标卡片、时间序列、异常状态）」字面含 GUI | O2：交付 CLI/headless 等价面 + `visualization` 侧时序数据模型与降采样纯函数，**不做 egui Widget**（O1 nav 冻结的直接后果）。台账该行状态写「CONDITIONAL（UI 未交付）」 |
| **D-110** | `JPA-09-004 §24.4` 字面把 POC-13/14/18 列为 P7 **前置门禁** | O3（用户裁定）：改为随各 Stage 附带补验 + CONDITIONAL 上限（§3 表）。**这是流程偏离而非范围偏离**：三项 PoC 的交付物一份不少、报告一份不落，只是时点后移 |
| **D-111** | `JPA-09-003 §4.4` / `JPA-03-009` 的 OTLP receiver 含 **gRPC**；P6 D-94 已把 OTLP 挂到 P7 | Stage 8 只做 **OTLP/HTTP** 接收（`std::net::TcpListener` + 独立线程 + 有界 `sync_channel`，只听 `127.0.0.1`，端口 0 起回读，拒分块传输）；**gRPC 不做**（需 HTTP/2 + protobuf 代码生成，与 O4 直接冲突）、**TLS 不做**、Metrics/Logs 计数显式 Unsupported（沿用 D-94） |
| **D-112** | 计划 Stage 1 要求给 `tokio` 加 `"process"` feature 并「过编译门」，加不上则退回 `std::process` + `spawn_blocking` | **预先登记，Stage 1 出口改判**：`cargo check --offline --workspace` 实跑后确定走哪条；当前 `Cargo.toml:78` 的 tokio features 为 rt-multi-thread / time / sync / fs / macros / io-util，**不含 net 与 process**。明确**不开 `"net"`**（OTLP 接收走 std，不赌 socket2 闭包）。<br>**Stage 1 出口改判结果：不退回 `std::process`**——加 `"process"` 后 `cargo check --offline --workspace --all-features` 通过，`Cargo.lock` 新增 `signal-hook-registry 1.4.8`（registry cache 内已有该 crate），故 Stage 3 的 `bridge.rs` 走 `tokio::process::Command`，本条按计划要求的「退回路径」不成立 |
| **D-113** | 计划 Stage 5 原文写容器臂「读 UNAVAILABLE + reason=`EnvironmentRestricted`」，而 `crates/domain/src/capability.rs:38` 的七值里**没有 `EnvironmentRestricted`** | 以代码为准：用既有 **`UnavailableReason::ServiceNotRunning`**（注释原文「依赖的外部服务未运行（容器运行时 daemon 缺席）」，语义精确命中）。**不新增枚举值**（新增即造第二套词）。这是 P6 **D-101**（计划字段名与实现名不符）的同族再现 ⇒ 连带 **PD-32** |
| **D-114** | 计划 §Summary 与 §Stage 1 第 5 条把 `EntityMapping` 基线写成 **23**，而 `crates/application/tests/architecture_guard.rs` 实测断言是 `mapped >= 24`（P6 已把该差一写在断言注释里：`Stack` 只计进了测试数、未计进映射分类数） | 采「**计划数 = 基线 + 3**」的意图读法：P7 目标为 **27**（24 + Stage 2 的三则）而不是书面的 26。且计数断言**必须在 Stage 2 改**（映射真正出现的那一轮）——Stage 1 就把门槛抬到实测之上等于用红灯当 TODO。Stage 1 已交付该条的其余部分：collector 可见 `domain` 的**显式注释 + 正向断言**（六包逐个 `deps_of(...).contains("jpa-domain")`） |
| **D-115** | 计划 §Stage 1 第 4 条字面是「`collector-*` 之间不得互相依赖（JMX/Attach/JFR/OTel 四兄弟 + core）」；按字面把 core 也放进互斥集，会立刻把**同一条计划自己要求的边**（`jmx → core`，§Stage 1 依赖表每一行都有它）判红 | 采「互斥集 = 四个适配器，`collector-core` 是唯一被允许的共同上游」的读法，另补反向断言 `core ↛ 四个适配器`（初版确实按字面写、当场判红、随即改正 ⇒ **PD-35**） |
| **D-116** | 计划 §Assumptions 写「`serde_json`/`tempfile`/`cc` 已在 workspace 或 cache」——实测**根 `Cargo.toml` 的 `[workspace.dependencies]` 里没有 `cc`**，只有 `Cargo.lock:260` 的 `cc 1.12.0` 与 cache 里的 `cc-1.12.0.crate` | `crates/agent-jvmti/Cargo.toml` 的 `[build-dependencies]` 钉 **`cc = "=1.12.0"`** 而不是 `"1"`：写 `"1"` 会让 cargo 去解析 cache 里不存在的更新版本，`--offline` 下表现为解析失败而不是「就用 1.12.0」。该结论由 Stage 1 的 `cargo check` 实跑得出，**不是**沿用书面假设 |
| **D-117** | 计划 §Stage 1「存储侧接线」只点名三处需同步（`migration.rs:895/896` 两处 pinned assert、`consistency.rs`、`repository.rs`），但**第四处 `table_count == 60` 硬编码在 `crates/storage/tests/migration.rs:78`**——它是唯一真正盘上实测（`PRAGMA` 计数）的那一条，前三条都只读常量 | Stage 1 全量 `cargo test` 首轮唯一失败就是它（`left: 64 / right: 60`），已改为 **64** 并在注释写明「前三条验目录声明数、本条验 DDL 真的生成了这些表」的分工。<br>登记为 **PD-36**：新增存储对象时的 pinned-assert 清单必须从「读常量的单测」扩到「读盘上的集成测试」，两者不可互替 |
| **D-118** | 计划 §Stage 2 要求 `domain::metric` 建 `RetentionPolicy`，而 `crates/storage/src/traits.rs:611` **已有同名的 `RetentionPolicy`**（按数据类型的保留天数，含 `raw_jfr_days`/`hprof_days`…），`storage::lifecycle::retention` 则是到期判定与清理的唯一执行体 | **采计划字面建 `domain::metric::RetentionPolicy`** 但钉住分工边界：domain 侧只描述「一条指标序列各层保留多久 / 降采样粒度」的**语义声明**，**不含任何删除能力**（无 `delete`/`purge`/`remove` 方法），由 `metric_aggregate.retention_class` + `expires_at` 两列把判定输入交给既有 `storage::lifecycle::retention`——即计划 §Stage 4「**不建第二套清理**」的落点。两者不同命名会迫使 collector 侧再造一枚镜像类型（domain 不得依赖 storage，由守护已钉），同名则强制读者走全限定名。<br>证据：`crates/domain/tests/enum_cardinality.rs` 的 `metric_retention_declares_no_deletion_capability`（grep 断言本模块无删除 API）+ `crates/storage/src/lifecycle/retention.rs` 仍是唯一执行体（架构守护禁 `jpa-domain → jpa-storage` 已钉） |
| **D-119** | 计划 §Stage 2「落库」一句内同时给了**五个候选表**（`metric_definition`/`metric_point` + `capability_profile`/`collection_session`/`diagnostic_task`「择三」）与**一个固定数量**（「新增…三条 `impl EntityMapping`」，23 → 26），两者不可同时成立 | 采「**每条映射都必须有真实写入方**」的裁定而不是凑数：Stage 2 交 **3 条**（`MetricDefinition`→`metric_definition`、`MetricPoint`→`metric_point`、`DiagnosticTask`→`diagnostic_task`——三者被映射的领域对象都在本 Stage 新建）；`collection_session` 的载体是 `collector-core::contract::CollectionSession`（计划 §Stage 3 交付物，本 Stage 尚不存在该类型）、`capability_profile` 的写入方是 WP-P7-002 的探针（Stage 5）⇒ 分别挂 **Stage 3** 与 **Stage 5**。于是 P7 终态是 **29**（24 + 3 + 1 + 1）而不是书面的 26；守护门槛按 Stage 递增（24 → **27** → 28 → 29），每递增一次都要在该 Stage 的交付里给出写入方。<br>提前建出无写入方的映射就是「文档承诺而无实现」的 R-17 形状；本条与 **D-114**（基线 23 实为 24）合并读：`23 → 26` 的意图是「+3」，实测基线下即 `24 → 27` |
| **D-120** | **ADR-008 §5.2 表 1 字面只给了 13 行**，只覆盖 `CapabilityState`(7) × `UnavailableReason`(7) = **49 格里的 25 格**；余下 24 格是「直接/推导证据与**真实失败原因**共现」这一类矛盾构造（如 `VERIFIED + PermissionDenied`：既有硬结论又有不可得原因），ADR 未逐格给判定 | 按该表**末行自己给出的判定原则**「出现即视为构造缺陷，保守落 `UNKNOWN`」把它们全部外推为 `UNKNOWN`，落进 `crates/domain/src/capability.rs` 的 `SupportGrade::GRADE_TABLE`。**不新增 ADR 条款、不新增枚举值** ⇒ 外推方向是保守降知识而不是新语义。**需回写 ADR-008**：§5.2 后补一句「未覆盖的 24 格按末行原则落 UNKNOWN」。<br>证据：`crates/domain/tests/enum_cardinality.rs::support_grade_all_is_five_and_report_labels_reach_exactly_seven` —— 测试侧从 ADR §5.2 **独立誊写**的 49 格期望矩阵逐格比对，改任一侧必判红（定义与预言两份陈述，不是第二套事实） |
| **D-121** | 计划 §Stage 2「任务状态机裁定」要求 `phase ↔ TaskState` 用一张纯函数表钉住 + 「双向 `TryFrom` + 全排列基数断言」，但**没有说该表必须保持状态图的边**；实测 §7.3 的真实边 `STOPPING → FINALIZING` 映射后成为 `Cancelling → Running`，而 `jpa-task` 只允许 `Cancelling → Cancelled` —— 即「合法边映射后仍合法」在既有两套词表下**不可满足** | 不为过断言去改 `jpa-task` 的状态图（P3 已收口的唯一调度器），也不删 §7.3 那条边（规范事实）。裁定：**显式登记不可满足**并写一条会判红的用例 `edge_preservation_is_unsatisfiable_and_why` 钉住「哪条边、为何不可达」；将来若 `jpa-task` 新增该边，用例判红即提醒同步本条。**终态性（`is_terminal`）则逐格保持**，那一维不存在冲突 |
| **D-122** | 计划字面「双向 `TryFrom`」在映射表住的地方**编译不过**：`DiagnosticPhase` 来自 `jpa-domain`、`TaskState` 来自 `jpa-task`，两个均为外部类型，orphan rule（E0117）禁止为它们实现外部 trait；把 impl 挪进上游也不行——`domain` 不得依赖 `jpa-task`（守护禁边），而 `jpa-task` 依赖 `domain` 会让调度器认识诊断语义 | 按 orphan rule 的标准解法在 `crates/diagnostics/src/phase.rs` 加**一个** `#[repr(transparent)] SchedulerState(pub TaskState)` newtype（**只需一侧本地即可让两个方向都合法**，故只需一个 newtype 而不是两个）；语义零损失：双向 `From` + `Deref` + `into_task_state()`，模块头写明「映射表以外的任何用法都必须先拆」 |
| **D-123** | 计划 §Stage 2 要求 `MetricPoint` 的§8.4 **七属性齐全**，而 Stage 1 已定的 `metric_point` 表需要 `jvm_instance_id` 列的取值来源；若给 `MetricPoint` 加第 8 个字段即违反§8.4 的穷举陈述，且会让「哪些维度参与序列身份」出现两处答案（§8.5「相同维度 = 相同序列」） | 目标 JVM 归属走**约定维度键** `JVM_INSTANCE_ID_ATTRIBUTE = "jvm_instance_id"`（常量住 `domain::metric` 而不是 `data-access`，让写侧 normalizer 与读侧映射共用同一个键名，否则列会静默落 NULL）；`EntityMapping` 从 `attributes` 提取，键缺席即落 NULL 不猜。语义上与 OTel `service.instance.id` 同位——**目标实例在指标模型里本来就是一个维度**。<br>证据：`crates/data-access/src/entity_store/metric.rs:125` + `crates/domain/tests/serde_contract.rs::wp_p7_metric_objects_carry_schema_version_and_roundtrip` |
| **D-124** | 计划 §Stage 3 原文「响应八字段（`JPA-03-004 §5.5`：Request ID / Target Identity / Operation / Success / Result / Error Code / Error Message / Duration / Protocol Version）」——**括号里列的是九项**，而 `JPA-03-002 §15.5` 列的是八项（含 `Partial Result`、**无** `Target Identity`）；三处字面互不一致 | 取**两者并集 = 10 字段**落 `BridgeResponse`，并把两处规范各自独有、计划漏掉的 `Partial Result` 与 `Target Identity` 做成显式字段而不是塞进 `result`。理由：任一规范独有的字段被降级为 `result` 内部键，§16.4 的逐臂核对就没有可 `WHERE` 的列。落码面 `crates/collector-core/src/protocol.rs:393`，往返证据 `protocol.rs:1108`（两处独有字段共存的一行） |
| **D-125** | 计划 §Stage 3 的四条护栏含「**超长 varint** 一律报错不 panic」，但 JSON Lines 载荷里不存在 varint——那是 §15.5 三个候选方案中 Protobuf 一臂的护栏用词 | 落码取其**在本载体下的对应物**：数字字面量位数 `MAX_INTEGER_DIGITS=20`、递归深度 `MAX_DEPTH=64`、节点总数 `MAX_NODES=200_000`、未知字段数 `MAX_UNKNOWN_FIELDS=256`，且位数护栏必须是 `serde_json` **之前的文本扫描**（`protocol.rs:778`）——JSON 的 number 没有解析钩子，等 `serde_json` 解完再判就已经回绕成 `i64::MIN` 了。种子 09/10、07/08、05/06 三对分别钉住超限侧与护栏内侧 |
| **D-126** | 计划 §Stage 3 要求 `budget.rs`「复用 `kernel::procres` + `task::resource` 既有杠杆」，而 §Stage 1 的 `collector-core` 允许依赖列里**没有 `jpa-task`**（只有 `kernel`+`domain`）——同一份计划的两处不一致 | 开这条边，但**限定只许走到 `jpa_task::resource` 与 `jpa_task::core::definition`**，不得碰 `jpa_task::{scheduler, manager, worker}`。依据是「明确不做」第 7 条「不建第二套调度器」：借用预算算术 ≠ 把采集交给它调度（调度住在 Stage 7 的 `jpa-diagnostics::task`）。边界由 `crates/collector-core/src/budget.rs:951` 的用例点名断言把守，不是靠注释 |
| **D-127** | 入口文档 §4 第 1 条已记「`/usr/libexec/java_home` 的返回值不能信」（不带参数时返回 default，与请求版本无关）；Stage 3 实测到**第二种错法**：`java_home -v 1.8` 返回 `/Library/Internet Plug-Ins/JavaAppletPlugin.plugin/Contents/Home`，它是一台 **JRE**，`lib/tools.jar` 不存在 | `locate` 候选必须过两道独立核实：① 文件系统上看 `lib/tools.jar`（JDK 8）或 `jmods/jdk.attach.jmod`（JDK 9+）是否真的在位（`bridge.rs:254`）；② `"$java" -version` 实校 major。**只看 major 会放过一台没有 attach 能力的 JRE**，而 §15.5 的桥必须有 `jdk.attach`。用例 `bridge.rs:1227` 打的是这台 JRE 的形状 |
| **D-128** | 计划 §Stage 3 的「`kill` 前先看退出码」是针对**我们自己启动的桥**写的；`probe_version` 也要跑 `"$java" -version`，若照搬「超时即杀」就成了「为了探测去杀一个不是我们起的进程」 | `probe_version` 用 `Command::output()` 同步等待、**不自行 kill**。一次 `-version` 不返回意味着那台 JDK 已经坏了，处置是把它从候选集合里剔除而不是杀进程；§15.6 的资源回收纪律只约束我们自己启动的桥。门禁轮里这条走「有界候选集合 + 串行」而不是并发探测（`bridge.rs:1068`） |
| **D-129** | `kernel::ErrorKind` 定稿于 P1、只有 11 值（无 `EnvironmentUnavailable`），`kernel::ExitCode` 只有 19 值（无 `EnvironmentNotSupported`），而 `bridge.rs` 要表达「这台机器上没有合格的 Java 宿主」这类**环境事实**，词表里没有对应项 | 只做**映射**、不改内核词表：新增 kind 会连带打断 `enum_cardinality` 与 `error_code_label` 的既有基数断言，且不属于 P7 范围。映射表见 `bridge.rs:53` 起（「没有合格宿主」→ `UnsupportedVersion` + `CapabilityUnsupported`，理由是真正不足的是版本/attach 能力且 major 已被实校出来）。反证用例 `bridge.rs:1602`：「跑不起来」与「版本不对」必须落不同 kind |
| **D-130** | 计划 §Stage 3 写「取消**三径**（用户 / 超时 / 预算触发）」，而 `JPA-05-001 §7.6`（第 530-539 行）逐条列了**六项**且措辞是「必须支持」：另三条是 JVM 身份变化、安全策略触发、采集器异常 | 采六条，落 `CancelReason` 七值（六径 + `Unknown` 兜底）→ `SessionState` 的**纯函数投影** `terminal_state_of`；六径落**五个**终态（`UserRequested`/`Unknown`→`Cancelled`、`TimedOut`→`Timeout`、`BudgetExceeded`/`SecurityPolicy`→`Rejected`、`IdentityChanged`→`TargetExited`、`CollectorFault`→`Failed`）。依据不是「哪个字多」而是这三条在 P7 里必然发生：`PollOutcome::IdentityChanged` 已在协议层造出、`BridgeProcess` 崩溃就是采集器异常、`EmergencyStopRules` 就是安全策略。不建第二个「取消原因」枚举——`domain::diagnostic::CancelReason` 在 Stage 2 已定稿并进 `enum_cardinality` |
| **D-131** | 计划 §Stage 3 写「`fuzz/seed-corpus.sh` 增 bridge 语料段 + **`fuzz/corpus/bridge/`**」，但 `scripts/quality-gate.sh` 的 `run_fuzz_smoke()` 用 `fuzz/corpus/$TARGET` 判目录存在 | 语料目录名由门禁决定 ⇒ 建 `fuzz/corpus/parse_bridge_frame/`（26 条种子）。按计划字面建 `bridge/` 会让第 20 步的目录存在性断言直接判红，而改门禁脚本去适配 `bridge/` 会同时改掉「FUZZ_TARGETS 与 `fuzz/fuzz_targets/` 集合相等」这条断言的形状——那是 P3 起就在把守的、更值钱的一条 |
| **D-132** | 计划 §Stage 3 写「**`quality-gate.sh:87`** 的 `FUZZ_TARGETS` 六 → 七」，实测改动前该行在 **第 95 行**（P6 收尾后脚本比计划起草时又长了 8 行），本轮按本条裁定追加 4 行来源注释后即漂到第 99 行——**这条偏差自己就是行号会漂的现场证据** | 按**变量名**定位而不是按行号定位（`grep -n '^FUZZ_TARGETS='`），改完跑 `bash -n` 校验语法。同族教训见 **PD-36**：计划点名的行号是起草时刻的快照，会随上一轮收尾漂移；凡「按行号改」处一律改成「按符号名改 + 事后校验」 |
| **D-133** | 计划 §Stage 4 第 121 行字面是「职责严格限 `JPA-03-002 §15.3` **九条**」，实测该节编号到**第 10 条**（连接关闭）且另有六条禁止项——三处字面（计划 / 规范 / 本仓桥注释）互不一致 | 按规范原文的**十条职责 + 六条禁止**落码与写表，不按计划的「九条」裁剪（裁剪会丢掉「连接关闭」这条取消语义的落点）。桥侧逐条对照表见 `JmxBridge.java` 类注释；POC-13 §10.3 第 3 条给实测条数。<br>证据：`crates/collector-jmx/java/com/jpa/bridge/JmxBridge.java` 头部职责表 + `poc/reports/POC-13-实验报告.md §10.3` |
| **D-134** | `JPA-03-002 §15.5` 的消息示例把响应形状写成**单对象**（`object_name` + `attributes`），而 `MemoryPool` / `GarbageCollector` / `BufferPool` 是通配族——一个 `object_name` 对应 N 个实例，按字面只能一问一答（N 倍往返）或者由桥自己展开 | 取「扩展而非改写」：响应加可选 `instances` 段（每段自带 `object_name` 与 `attributes`），**无该段时 `decode_many` 退化为 `decode`**，既有单对象用例仍全绿。通配展开是桥侧一次 `queryNames`，不是 Rust 侧的多轮重试（否则 §8.2 的在途名额会被一个族吃光）。<br>证据：`normalizer.rs` 的 `decode_many` + 真 JVM 实测「8/6、3/2、3/2 实例」如实展开。**需回写规范**：§15.5 补一段通配形状 |
| **D-135** | `JPA-03-002 §13.4` 要求「断线期间旧值必须标 STALE 并显示最后成功时间」，但**没给陈旧窗口数值**——多久之内的旧值还能续展、超过就该断线，规范留白 | 定 `DEFAULT_STALE_TTL_MILLIS = 30_000` 并做成 `JmxConfig.stale_ttl_millis` 可配。取 30 s 的理由：它是 §8.1 最长默认间隔（10 s）的 3 倍，即「连续三轮没读到才放弃」，与背压挡下一轮不会误判。<br>证据：`adapter.rs` 的 `stale_reading_verdict` + 用例 `within_the_window_the_old_value_is_relabeled_stale` / `past_the_window_the_old_value_is_cut_off_but_still_disclosed`（正例与反例各一条，§13.4 两句都要有归属） |
| **D-136** | §15.7「Bridge 版本兼容」要求同一份 Java 源在 JDK 8 与 9+ 都能编，但**没写编译旗标约束**：源码注释含中文，而 JDK 8~17 的默认源码编码是平台编码（本机回 ASCII） | `javac` 一律带 `-encoding UTF-8`（不带会刷出数千条 `未编码 ASCII 字符` 告警，把真告警冲掉，等于 `-Xlint:all` 白开）。落进 `smoke.sh` 而不是靠人手敲。<br>证据：`crates/collector-jmx/java/smoke.sh` 的两臂编译行 + `POC-13 §6` 第 87 行 |
| **D-137** | 计划 §Stage 4 要求 Thread 族交「`ThreadMXBean` **状态计数**」、CPU 族交「**每线程 CPU**」，但 §15.3 的十条职责里**没有任何一条覆盖接口方法调用**（属性读不含 invoke），桥按字面只能做到「读 `ThreadCount` 之类标量属性」 | 在十条职责**之外**新增 `read_thread_info` 操作（属性 `AllThreadIds` + 操作 `getThreadInfo`），并在桥的类注释与 `bridge.rs::operation` 的文档里点名「这是 §15.3 之外的一条」。不新增职责编号（那是规范回写，不是本 Stage 的权限）。<br>证据：`bridge.rs:766` 起 + `POC-13 §8.4` 两臂实测（21：状态点 3 + 每线程点 34；8：3 + 30） |
| **D-138** | POC-14 的 A 臂要测「目标 JVM 自己的资源」，脚本按直觉写成 `/usr/bin/time -l java -cp … OnlineTarget &`，于是 `$!` 拿到的是 **`time` 包装进程的 pid**，不是 java 的 pid——轮询与最终 `maxrss` 对不上同一个进程 | 测量形状改为「先起 java、拿真 pid、再各自计时」；且明确 `getrusage(RUSAGE_CHILDREN).maxrss` 是**最大值不是求和**（多子进程时不能相加，POC-14 §9 的表因此按臂分列）。<br>证据：`poc/poc-13-jvm-online/measure-jmx-arm.sh` + `POC-14-实验报告.md §9/§12` |
| **D-139** | `JPA-03-002 §15.3` 第 7 条把桥的职责写成「属性读取 / 变更 / **通知** / MBean 元数据」一类能力集合，但本桥是**请求-响应**模型（stdin 一问、stdout 一答），没有服务端主动推送通道——同一份桥要做 Notification 得引入回调线程与事件帧，那是 §15.4 的 `Event` 通道而不是属性通道 | 本轮**不做** Notification 注册，并把它判成 `UNAVAILABLE(DisabledByTarget)` 而不是「没测」：这是十条职责逐条对照后**唯一**一条结构性做不到的，与「本臂未请求」（NOT_DETECTED）必须分列。§16.2 的「GC 事件通知」能力项在 Stage 6 由 JFR 臂承担。<br>证据：`POC-13 §8.2` 第 14 行 + 桥类注释 §15.3 对照表第 7 条的字面偏离说明 |
| **D-140** | 身份复核（`JPA-05-001 §7.6` 第 4 条）最干净的做法是直读 `Runtime#StartTime`，但把它加进规则表会**连带**改动两处已定稿的基数：§7 统一名表与 `metric_rule` 计数（Stage 2 的 `enum_cardinality` / 落库映射都按那份计数断言） | 不改词表：改用**推断**——握手取 `target_started_at_ms`，此后每轮 `观测时刻 − Uptime` 与之比对，阈值 `IDENTITY_DRIFT_TOLERANT_MILLIS = 5_000`（比任何真实时钟粒度宽、比一次 JVM 重启快）。该维度因此回报 `SupportGrade::PartiallySupported`（§16.4 的 `InstanceStartTimePrecision` 行本来就该是 PARTIALLY）。直读留 **P8**。<br>证据：`adapter.rs` 模块头 + `identity_grade()` + 用例 `a_reused_pid_identity_change_is_reported` |
| **D-141** | §3.7 给了「线程采集必须限制」五条（最大线程数 / 每次请求返回数量 / 栈深度 / 请求频率 / 单次超时），但**一条数值都没给** | 落 `DEFAULT_MAX_THREADS = 1000`、`max_stack_depth = 0`（默认不取栈：`getThreadInfo(ids, 0)` 不分配 `StackTraceElement[]`，那是上千线程 JVM 上唯一可接受的默认），且 payload 的 `max_threads` **只能在桥的 `--max-threads` 之下收紧**、不能放宽。栈与锁信息的完整采集归 WP-P7-009 的 thread dump 双通道。<br>证据：`JmxConfig::{max_threads, max_stack_depth}` 的 `validate()`（`max_threads == 0` 被拒——0 不是「无限制」）+ `JmxBridge.java::readThreadInfo` 的 limit 计算 |
| **D-142** | 规则表里 `jvm.threads.cpu.time` / `.user.time` 两条的 `attribute` 写的是 `ThreadCpuTime` / `ThreadUserTime`，但这两个名字在 `ThreadMXBean` 上**是带 `long` 形参的方法、不是属性**（属性表只有 `ThreadCpuTimeSupported` / `ThreadCpuTimeEnabled`）——照属性发出去只会拿到 `AttributeNotFoundException` | 新增 `metrics::is_method_backed()`，`plan_round` 用它过滤：**方法驱动的规则不进 `getAttributes`**。它们的真值由 `read_thread_info` 的响应产出（见 D-137），未开按需面时根本不采（`MetricCatalog::new()` 里没有这两条规则）。<br>证据：`metrics.rs:1146` 起的注释 + 用例 `thread_cpu_time_is_not_in_the_default_catalog` 与 `the_opted_in_catalog_pushes_per_thread_points_through_the_adapter` 里的属性名反证（首版正是「台账里一条永久 ABSENT 而真值没人读」的形状） |
| **D-143** | §8.1 表把「线程详细信息」的默认间隔列写成**「按需」**，于是 `SamplingGroup::ThreadDetail` 没有成员 MBean 键（`keys()` 为空、`interval()` 为 `None`）——但「状态计数 + 每线程 CPU」这些数据实际住在 `java.lang:type=Threading` 上，而那个键属 `ThreadCount` 组（5 s） | 不新增第十一组、也不把 Threading 键挪组（那会改掉 §8.1 的分组事实）：按需面**复用 Threading 组本轮已被放行的键集**作为触发条件——`thread_detail_due = 开关 && 范围内 && on_demand_keys() ⊆ 本轮到期键`。这样间隔、背压、公平序全部由同一个 `Scheduler::plan` 决定，不另开旁路。<br>证据：`adapter.rs::due_keys` 的注释与用例 `the_thread_detail_request_follows_the_threading_group`（断言「详情请求数 == Threading 到期轮数」）+ POC-13 §8.4 第 3 条（5 s / 16 次 poll 只发 1 条） |
| **D-144** | §3.7 尾两句要求「线程 CPU Time 需要检查支持状态和启用状态」「不能在没有授权和资源评估的情况下自动开启」，但**没说授权位由谁给**——JMX 层没有「授权」概念，`ThreadCpuTimeEnabled` 本身是个可写属性 | 两层分离：**授权位**是调用方给的 `JmxConfig::thread_cpu_time`（默认 `false`，且未开按需目录时 `validate()` 直接拒绝），**能力位**由桥回读 `ThreadCpuTimeSupported` / `ThreadCpuTimeEnabled` 并原样写进响应披露。桥**绝不调** `setThreadCpuTimeEnabled(true)`——那是替用户改目标 JVM 的运行状态。<br>证据：`JmxBridge.java::readThreadInfo` 的 `cpuUsable = wantCpu && supported && enabled` + `ThreadDetail::cpu_absence_reason()` 三档归因 + 用例 `a_disabled_thread_cpu_is_an_absence_not_a_row_of_zeroes` |
| **D-145** | §15.3 第 6 条只写「TabularData 解析」，未点名**枚举**这一类：`ThreadInfo.threadState` 经 JMX 映射成的是 `TabularData`（行里只有 `type` / `name` 两列），而不是字符串——直接 `as str` 会得到「没有 state 键」，于是状态分布恒空 | 桥侧加 `threadStateName()` 拆 `name` 列；Rust 侧词表外状态计入 `OTHER` 并让质量降 `PARTIAL`，各态合计恒等于枚举条数的不变式由用例钉住。<br>证据：`JmxBridge.java:868` 起的注释 + `metrics.rs::an_unknown_state_is_disclosed_not_folded_in` |
| **D-146** | §15.5 给了消息形状，没给**invoke 签名串的写法约定**：JMX 的 `MBeanServer.invoke(name, op, params, signature)` 里 signature 用的是**类名**而不是 JVM 描述符——写 `"I"` 会拿到 `ReflectionException`，而 `long[].class.getName()` 恰好是 `"[J"`、`int` 则必须写 `"int"` | 桥内一律用 `long[].class.getName()` / `"int"` 两个字面量，并由两臂实测确认（同一份源在 8 与 21 上都取到 `CompositeData[]`）。写进注释是因为它是**静默失败**：签名错了不会编译失败，只会永远拿不到线程集合。<br>证据：`JmxBridge.java:774` 起的注释 + `POC-13 §8.4` 两臂每线程点数非 0 |
| **D-147** | §13.1 的十值质量词表（VALID / PARTIAL / … ）需要落在指标点上，而 `MetricPoint::quality` 的类型是 `QualityState`（只有 Observed / Inferred / Unavailable 三值）——`PARTIAL` 与 `VALID` 在那一列上**同形**，从表里看不出「这是一个被截断/含未知态的分布」 | 不扩 `QualityState`（那是 §8.4 的穷举陈述，且 Stage 2 已进基数断言）：把 §13.1 标签落在**维度属性** `census_quality`，且**只在非 VALID 时写**（VALID 也写就等于给每行加一个恒真的噪声维度）。截断另有一个 `truncated` 属性。<br>证据：`metrics.rs::census_points` + 用例 `a_partial_census_labels_its_points` 两档 assert |
| **D-148** | 计划 §Stage 4 把 POC-13 的验证件写进 `poc/poc-13-jvm-online/`，而该 PoC 的 Rust 侧要用的类型（`JmxAdapter` / `MetricCatalog` / 桥工厂）全在 `crates/collector-jmx` 里——搬进独立 poc crate 会需要把 crate 的私有面公开，或者复制一份编排代码 | POC-13 的 Rust 臂落 `crates/collector-jmx/examples/live_smoke.rs`（同一 crate、可直接用 `pub(crate)` 之外的公共面），Java 目标与测量脚本仍住 `poc/poc-13-jvm-online/`。`poc/Cargo.toml` 的 members **不增**（POC-13 没有独立 Rust crate）；计划里「poc members 13 → 14」的那一步属 Stage 5 的 attach 臂。<br>证据：`poc/Cargo.toml` members 仍为 13 项 + `POC-13 §6` 的复跑命令 |
| **D-149** | `JPA-ADR-003` D2 原文写「归并判定……正式实现入 `jpa-kernel`/`jpa-domain`」，而计划 §Stage 5 把「身份分量组 + 多路枚举 + 不一致降级」整条交给 `collector-attach` | 按计划执行（落 `collector-attach::identity`），理由三条：① 分量采集要 fork `ps`/`jcmd`，放进 kernel/domain 会让它们的依赖面从「纯值类型」变成「会起进程」；② `ProbeValue`/`CapabilityProfile` 已在 `domain::capability` 落地，本模块**复用**而不另造七态（ADR-003 D3 硬要求）；③ 归并判定是 `discovery.rs` 的必要配套。ADR-003 D2 的落点表述走规范回写。<br>证据：`identity.rs:8-23` 模块头三条理由 + `grep -c 'use jpa_domain::capability' crates/collector-attach/src/identity.rs` |
| **D-150** | ADR-003 D2 的四步归并只有一句「同会话优先」，`JPA-03-004 §3.4` 只说「PID 可能被复用」——**两条合起来不足以判**：按字面只比会话，会让第 2 步「pid 不同 → DIFFERENT」永不可达 | 三处口径由本模块定并写进函数文档：① 第 1 步必须同时满足「同会话 + 同 PID + 同 host」；② `host_id` 只在**两侧都可用且不相等**时判不同（一侧不可得就判不同等于猜两台机器不同）；③ 秒级缺失直接 `Indeterminate`，不得退而用毫秒证伪（那会把「lstart 探针失败」伪装成「毫秒证据充分」）。<br>证据：`identity.rs:212-225`（三处口径均写进 `decide_reuse` 的函数文档）+ `grep -c '    #\[test\]' crates/collector-attach/src/identity.rs` = 23（含四步各自的反例分支） |
| **D-151** | `domain::capability::UnavailableReason` 只有六类，**没有「目标未配置」这一项**；而「目标 JVM 未开 GC 日志」既不是平台不支持也不是超时 | 映射为 `(Unavailable, DisabledByTarget)`——六类里唯一同时满足「结构性（重试无意义）」与「原因是目标侧」的取值；evidence 必带 `VM.command_line` 原文摘要，不得只写结论。<br>证据：`capabilities.rs:30-33` + 该模块的 GC 日志臂用例 |
| **D-152** | 计划 §Stage 6 写「JDK 8u202 无 JFR ⇒ 出 `UNSUPPORTED`」，但本机实测 8u202 的 `jcmd help` **含** `JFR.start/stop/dump/check`，`JFR.check` 回 `Java Flight Recorder not enabled. Use VM.unlock_commercial_features to enable.` | 命令存在且被**商业特性门控**，写 `UNSUPPORTED`（= 结构性不提供）会被实测证伪。本模块落 `(Unavailable, DisabledByTarget)`、§16.4 标签 `UNAVAILABLE`、evidence 保留 `jcmd` 原文。该结论同时是给 Stage 6 的前置事实。<br>证据：`capabilities.rs:34-39` + 本轮 `jcmd <pid> help` 与 `JFR.check` 输出 |
| **D-153** | POC-02 的 `Exec2::looks_attach_disabled()` 把 `attachnotsupported` 一律读成 attach 被禁用；而本机实测**不存在的 PID** 在 JDK 21 上恰恰抛的就是 `AttachNotSupportedException: pid: 999999, state is not ready to participate in attach handshake!`（JDK 8 则是 `IOException: No such process`） | 判定顺序改为**先** `TargetGone` 的具体文本、**后** `AttachDisabled`，并把分类从 POC-02 的两态拆成四态（含 `PermissionDenied` 最先判）。把「目标已退出」读成「目标禁用 attach」会让可行动建议完全反向（前者重试/换目标，后者改 JVM 参数）。<br>证据：`capabilities.rs:40-45` + `classify_failure`（`thread_dump.rs:334-348`）的刻意顺序注释 + `transport.rs:16-18` |
| **D-154** | `VirtualMachine.attach(pid)` 本身支持**自 attach**（挂自己），而计划 §Stage 5 只写了一句「自 attach 不需要」 | 不是「没实现」而是**类型上装不出来**：`attach::operation` 里没有 `self_attach` 常量，也不为它留扩展位——JPA 是外部进程（JPA-ADR-003 D2、§1.4 非目标），桥宿主 JVM 与目标 JVM 必然不同。<br>证据：`attach.rs:33-37` + 用例 `the_dispatch_table_offers_none_of_the_forbidden_capabilities`（同时断 Java 派发表在字符串上不含 `self_attach`、且 `is_allowed("self_attach")` 为假） |
| **D-155** | `JPA-05-007 §6.3` 流程的第 2、3 步（Authorization、Agent Artifact Verification）需要 `jpa-security` 的 `Approval`/`IssuedToken`，但计划 §Stage 1 的依赖表禁止 collector 依赖 `security` | `AgentArtifact` 接受一个**已由上层判定**的 `approved` 位 + 校验事实；本模块只保证「未验证就不发请求」（`verification_gaps()` 非空即拒），不自己签发授权。§6.4 第 7、8、9 项（权限范围/资源预算/允许操作）是**会话级**策略，不属工件自身，故不在校验表里。真正的授权接线在 Stage 7 `diagnostics::policy::authorization`。<br>证据：`attach.rs:38-40` + `AgentArtifact::verification_gaps` 的注释与用例 |
| **D-156** | 计划 §Stage 5 与 `JPA-04-007:34/:368` 原文写「`Locked ownable synchronizers` 只有 `jstack -l` 才输出」——这是 POC-11 首轮**双变量混淆**的残留（同时改了工具与标志） | 真机固定同一 PID 只改标志重测：`jcmd Thread.print` **0** / `jcmd Thread.print -l` **15** / `jstack` **0** / `jstack -l` **15**（JDK 8u202 同为 0/14/0/14）⇒ **ownable 段由 `-l` 决定，不由命令决定**。ABSENT 纪律本身完全成立，只是挂靠点从「缺 `jstack`」改成「缺 `-l`」；规范原文行待回写（P3 **D-33** 已就地更正同一件事）。<br>证据：`thread_dump.rs:14-20`（实测第 1 条）+ `crates/collector-attach/tests/thread_dump_live.rs` 用例 `the_long_listed_flag_decides_ownable_on_a_real_jvm` + `poc/reports/data/POC-13-threaddump-{jdk21,jdk8}.txt` |
| **D-157** | 「Thread Dump 含虚拟线程标记」这一维度在 JDK 21 上**两个通道都拿不到**（`Thread.print` 只接受 `-l`/`-e`，`virtual` 是非法参数；未挂载的虚拟线程不进快照），而 `UnavailableReason` 六类里没有「手段不产出该维度」 | 唯一不撒谎的既有枚举项是 `OutOfScope`（不是 `Unsupported`——平台支持虚拟线程；也不是 `DisabledByTarget`——目标确实起了 4 台）。投影成 §16.4 的 `UNAVAILABLE` 并在 evidence 里写明目标自述台数。<br>证据：`thread_dump.rs:602-606`（`VirtualThreadVisibility::probe` 的 `D-157` 注释）+ 真机行「虚拟线程可见性：0 台列出（目标自述 4 台）」 |
| **D-158** | §15.7「Bridge 版本兼容」只约束**编译**（同一份源要过 JDK 8 与 9+），没说**运行期** classpath：JDK 8 的 `com.sun.tools.attach` 住在 `lib/tools.jar`，只给 `javac -cp` 不给 `java -cp` 时桥宿主起来就报 `ATTACH_UNSUPPORTED: 当前 JVM 看不到 com.sun.tools.attach` | 起桥一律走 `JavaInstallation::classpath_for_bridge()`（JDK 8 追加 `lib/tools.jar`，9+ 只给类目录），并把拼好的串经 `classpath_flag()` 记进报告（不硬编 `:`，否则 Windows 上会给出骗人的记录）。这是 `collector-core::bridge` 模块头预言的「Stage 5 的 attach 会在运行期才炸」兑现。<br>证据：`examples/live_smoke.rs:146-157` + `poc/reports/data/POC-13-attach-jdk8.json` 的 `bridge_classpath` 字段（含 tools.jar）+ 该行六操作 PASS |
| **D-159** | 计划 §Stage 5 原文写 `getManagementAgent().startLocal()`，而它只能从 `vm.getClass()`（= `sun.tools.attach.HotSpotVirtualMachine`）上拿到；JDK 9+ 的 `jdk.attach` **不把 `sun.tools.attach` 导出给 unnamed module**，从它身上拿到的 `Method` invoke 直接 `IllegalAccessException` | 反射一律改在**公开类** `com.sun.tools.attach.VirtualMachine` 上查同名方法（虚分派仍走实现类覆盖版）。`javap -public` 证实六个方法（`detach`/`getAgentProperties`/`getSystemProperties`/`loadAgent`×2/`startLocalManagementAgent`）在 JDK 21 与 JDK 8u202 tools.jar 上**逐字一致** ⇒ 走公开类不丢任何能力。`getManagementAgent` 是全文件唯一刻意留在 `vm.getClass()` 的查询（公开类上没有），并给它加了 `IllegalAccessException` 降级保护。**同口径参照 `JmxBridge.java:312-362`——它从一开始就只在 `vmClass` 上查。**<br>证据：`AttachBridge.java` 的 `vmMethod()` javadoc + 修前真机四条挂、修后两臂六操作全 PASS（`POC-13-attach-{jdk21,jdk8}.json`） |
| **D-160** | 「快照里能 grep 到 `VirtualThread` 字样」曾被当作虚拟线程可见的证据（旧判据按文本计数得 1 行），但真机唯一命中是**载体辅助线程** `"VirtualThread-unparker" #33 [35587] daemon … nid=35587` | 计数判据收窄为**线程块首行的独立 `virtual` token**（`has_virtual_modifier`）；文本字样另存 `carrier_helper_rows` 只用于 ABSENT 披露，并把 `NotVisible` 改成带 `carrier_helper_rows` 的结构化变体。文本 grep 会把「0 台可见」报成「1 台可见」并给出 Available，直接违反 `JPA-04-007 §1` 第 3 条（逻辑线程与载体线程分离）。<br>证据：`thread_dump.rs:366-378`（两个字段的语义收窄）与 `:492-508`（`has_virtual_modifier`）+ 用例 `a_carrier_helper_mention_is_not_a_visible_virtual_thread`（用真机原文常量）+ 两臂真机行（jdk21 载体字样 1 行 / jdk8 0 行） |
| **D-161** | 本模块头原写「一个线程名、一个锁对象地址都不往外传」，但真机证明「持有条目数 == 目标装载的 holder 数」不成立：同一台 `LockTarget` 不起代理数出 **2** 条，本工具为拿本地连接器起过 JMX 代理后数出 **3** 条（多出来的属于代理自己拉起的 `"RMI TCP Accept-0"`） | 边界**改述而不缩小**：锁对象地址、锁类名、栈帧结构仍然一个不进计数结构；唯一新增的是「块首行原文的投影」形式的**线程名归因**（`held_by_thread`），因为正文本身就是逐字交给 parser 的，名字不是新增泄漏面。真机断言相应从总量改为三条：每台 `lock-holder-<i>` 看得见且恰好持有 1 条、`lock-waiter-*` 看得见但持有 0 条、多出的条目必须归因到非负载线程并落报告（这条披露本身就是 `JPA-05-007` 要的「对目标的可见影响」）。<br>证据：`thread_dump.rs` 实测第 7 条 + 用例 `held_rows_are_attributed_to_the_thread_that_claims_them` / `an_absent_thread_and_an_idle_thread_are_different_facts` / 改造后的 `the_report_carries_no_parsed_thread_or_lock_identity`；真机行「自持锁注入：…其中非负载线程 ["RMI TCP Accept-0"]」 |
| **D-162** | 目标负载 `LockTarget` 要跨 JDK 8/21 编译，`Thread.ofVirtual()` 只能走反射；但 `ofVirtual()` 返回的实现类 `ThreadBuilders$VirtualThreadBuilder` 是**包私有**的，`builder.getClass().getMethod(...)` 拿到的 Method invoke 会被拒 | 方法一律从**公开接口** `java.lang.Thread$Builder` 上查（`name`/`start`）。这条必须写进注释是因为它是**静默失败**：编译不报错，只会让这台目标静默退化成平台线程（`virtuals_mode=platform-fallback`），从而抽掉「两通道 0 出现」这个负面结论的被测对象——正是类注释警告的假绿形状。<br>证据：`LockTarget.java:90-135` javadoc 与反射体 + 两臂真机 `virtuals_mode`（jdk21 `ofVirtual` / jdk8 `platform-fallback: NoSuchMethodException`，JDK 8 本就无 `ofVirtual`） |
| **D-163** | `JPA-03-004` 与计划 §Stage 5 都只要求「`DisableAttachMechanism` 报错原样映射 `DisabledByTarget`」，隐含假定**失败文本能定因**。四格真值已知态实测（POC-13 §17.4）推翻了这个假定：JDK 21 把「PID 未分配 / 活着的非 JVM / 已退出的 JVM」**合成为同一句** `state is not ready to participate in attach handshake!`；JDK 8 把「活着的非 JVM」描成 `Unable to open socket file: target process not responding or HotSpot VM not loaded`——而这句在 Linux HotSpot 上的含义是**目标禁用 attach**。只读文本的命中率：21 臂 1/4，8 臂 3/4 | 采「**文本不定因，旁证定因**」：新增 `AttachDenial::NotAttachable` 变体与 `DenialEvidence { process_alive, disable_flag }` 入参。歧义句在**有旁证**时按「已不在 ⇒ `TARGET_GONE`、活着且无旗标 ⇒ `NOT_ATTACHABLE`」分裂，**无旁证**才保留 Linux 口径；同时新增 `does not support the attach mechanism` 针并前置（21/8 两代禁用真形），否则仅有异常原文时无稳定码的禁用目标会被读成 `NOT_SUPPORTED`，给用户一条「去改目标 JVM 参数」的**错可行动建议**。`attach_with_evidence` 保证会话落态与返回的 `JpaError` 同源。<br>证据：`crates/collector-attach/src/attach.rs`（`classify_denial_with` + 四串实测原文常量）+ 三用例 `measured_texts_classify_correctly_without_any_evidence` / `out_of_band_evidence_splits_the_ambiguous_socket_file_text` / `evidence_driven_denials_reach_the_session_and_the_error_together` + `AttachBridge.java::attachErrorCode` 同针（javadoc 写明「本码不是终判」）+ `poc/reports/data/POC-13-arms-{jdk21,jdk8}.json` 的 `denial_matrix` 四格。Linux 臂文本形状列入 §12 待补环清单 |
| **D-164** | 计划 §Stage 5 写「`ps`/`jps`/`/proc`/`libattach` 枚举多路，**多路不一致时降级为 UNKNOWN 并披露分歧**」，但未说「枚举工具自身算不算一台 JVM」。实测：`jps -l` 会**把执行枚举的自己列进结果**（21 臂 `jdk.jcmd/sun.tools.jps.Jps`，8 臂 `sun.tools.jps.Jps`），而 `ps -axo comm=` 侧看不到它（macOS 上 `jps` 是原生启动器，comm 末段不是 `java`）——两路必然分歧 | 采「**自污染是契约而非细节**」：排除规则同时按 `/` 与 `.` 切末段（只按 `/` 切认不出带模块前缀的 21 形），并把「排除条数」作为可披露字段 `self_jps_rows`；降级判定只用**未被解释的**差异。不排除的直接后果是臂 1 恒 `PARTIALLY_SUPPORTED`（本轮实测就是这个形状），重则把采集挂到一台随时会退的 `jps` 上。产品侧 `collector-attach::discovery` 走 `ps` + `jcmd -l` + `/proc`，**不用 `jps`**，本轮不受害；一旦改用 `jps` 这条就是必改项。<br>证据：`poc/poc-13-jvm-online/src/discovery.rs`（`is_own_tool` 双切 + `reconcile` 的 `own_jps`/`jps_unexplained` 划分）+ 用例 `jps_lists_itself_and_that_is_not_a_divergence` + 两臂 `discovery` 段（排除前 PARTIALLY_SUPPORTED，排除后 SUPPORTED） |
| **D-165** | `JPA-09-004 §17.4` 要求「记录环境与工具版本」，`measure-jmx-arm.sh` 用 shell 拼接落 `POC-13-env.json`。但该文件**不是合法 JSON**：`java -version` 首行自带双引号（`openjdk version "21.0.13.1"`）未转义，只有解析方会炸；同时 `arms_pending` 写的是一套与 §17.2 无关的臂名（`C-high-frequency/D-attach-intervention/E-agent/F-otlp/G-offline`），而生成脚本早已改成 §17.2 词表——即**证据件与其生成器不一致**，它是手改而非脚本产出 | 采「生成即校」：`jstr()` 只转义 `\` 与 `"`，写完立即 `python3 json.load` 失败即 `die`（环境档坏得能不能被读到，决定了整臂开销结论可不可复现）。存量文件按原实测值修复（仅补转义 + 把臂名换回 §17.2 词表，**不改任何测量值**），并在 POC-14 §5 写明「本件是 Stage 4 指纹，F 仍列 pending」。<br>证据：`poc/poc-13-jvm-online/measure-jmx-arm.sh:98-135`（`jstr` + 写完即验）+ `bash -n` rc=0 + 本轮全量 `poc/reports/data/*.json` 解析普查（**56 个件，修前唯一 BAD 就是它**） |
| **D-166** | `JPA-03-004` 只写「Attach 必须可超时」不给数值，计划 §Stage 5 也未给。本轮定 `AttachTimeouts::defaults()` attach = 10 s，但实测 `jcmd` 对一台**活着的非 JVM** 要 **≈5.5 s** 才失败（两代 JDK 同量级，它在等 attach 握手而不是立即报错） | 采「**默认值不得往下调**」这条件写入规范：10 s 高于 5.5 s，失败仍带可归因原文；若调到 5 s 以下，一次本可归因的 `NOT_ATTACHABLE` 会被压成 `TIMEOUT`（丢掉 D-163 刚拿回的定因能力）。不反向调高是因为目标无响应时用户等 10 s 已是产品上限。<br>证据：`POC-13-arms-{jdk21,jdk8}.json` 的 `denial_matrix` 非 JVM 格 ms（5 622 / 5 493）+ POC-13 §17.4 第 3 条与 §18 第 3 条 |
| **D-167** | 计划 §Stage 5 第 2 条要求探针「**写 `capability_profile`**」，但既未给行粒度、也没说 `probe_source` 这一列装什么；而 `crates/storage/src/sqlite/migration.rs:426` 的建表注释把 `probe_source` 举例成 **ps/jps/libattach**（那是**发现通道**，已有 `discovery::DiscoverySource` 承载），而探针真正需要披露的是**这项结论靠哪条通道探到的**（jcmd / jmx / 外部命令 / /proc / 根本没探）——两个语义同名不同义 | 三处裁定：① **新建** `domain::capability::CapabilityProbeSource`（5 值 + `#[default] #[serde(other)] NotProbed`）而**不复用** `kernel::SourceKind`（12 值，语义是「产物从哪来」）也不用 `DiscoverySource`（3 值，语义是「进程怎么被找到」）——依据 `JPA-02-012 §24.10` 第 1 条「禁止同名词不同语义」；migration.rs 的注释措辞走规范回写。② **行粒度 = 一项能力一行**（表本就有 `capability_kind` 列与 `(jvm_instance_id, capability_kind)` 复合索引），主键 `profile_id#能力编码`，`profile_id` 三级退化 实例 UUID → `pid:N` → `unbound`（不得落 NULL，否则失去 `put` 的「存在则整行替换」幂等面）。③ 通道**只在装配点标一次**（`jcmd_channel`/`jmx_channel`/`external_channel`/`procfs_channel`）而 `unprobed_entry` 保持 `NotProbed`，「忘了标」因此是可测形状而不是静默 NULL。**本条同时是 D-119 要求的「门槛递增必须给出写入方」**：守护 **27 → 28** 的写入方即 `capabilities.rs` 的 16 项探针 → `CapabilityProfile::rows()` → `entity_store/capability.rs`。<br>证据：`crates/domain/src/capability.rs`（枚举 + `profile_id()`/`rows()`/`CapabilityProfileRow`）+ 用例 `probe_source_defaults_to_not_probed_and_is_only_set_explicitly` / `rows_are_one_per_kind_with_a_replayable_identity` / `entry_json_without_source_still_parses` + `crates/domain/tests/enum_cardinality.rs::capability_probe_source_is_a_closed_vocabulary_with_one_non_channel` + `crates/collector-attach/src/capabilities.rs` 三用例（含 `injected_jmx_evidence_switches_the_channel_but_not_the_others` 反证「按 kind 填硬通道表」）+ `crates/data-access/tests/entity_store.rs` 两用例（往返 + I6 等级列漂移判红）+ `crates/application/tests/architecture_guard.rs:956-981`（28 门槛与新分文件读取） |
| **D-168** | 两处锚点差同时存在：① 计划 §Stage 6 写「`recording.rs` …四操作生命周期」并引 `JPA-03-003 §5`，而 JFR 生命周期的正文实际在 **§4**（§5 是事件与采样）；② 同一句写「`default` / `profile` / 自定义最小集**三档**」，而 `JPA-03-003` 的事件开关表给的是**八项事件族开关** | 采「**三档是策略、八项是参数**」而非压平：`policy_templates.rs` 建 `TemplateTier{Default,Profile,Minimal}` 三档 × 八模板（每模板逐项写 `families` + `sampling`），三档↔八项**显式建映射**而不是把八项压成三项、也不把三档拆成八档。压成三项会丢失「哪个族被关」的可审计面，拆成八档又与 §Stage 6 的档位语义冲突。<br>证据：`crates/collector-jfr/src/policy_templates.rs:13`（模块头写明锚点差与映射）+ `crates/collector-jfr/src/lib.rs:12`（模块表引 §4 而非 §5）+ 该模块 23 条用例 |
| **D-169** | 计划 §Stage 6 字面写「**JDK 8u202 无 JFR ⇒ 出 `UNSUPPORTED` + 真实原因串**」。实测推翻：8u202 上 `VM.unlock_commercial_features` rc=0 后 `JFR.start/check/dump/stop` **全部成功**，并产出 395 864 字节的 `FLR\0` 0.9 文件——只是该 JDK 的 `bin` 目录**不含 `jfr` 工具**（含 `jmc`） | 改判为「**可录不可读（无独立证人）**」而非「无 JFR」：`collector-jfr` **不得**在未探测时冒充能解析 0.9（`recording.rs:1354` 的披露串同时写上「`parser-jfr` 侧 `Only versions 1.x and 2.x` 拒读」与「8 不带 jfr 工具」两个事实），真正的 `UNSUPPORTED` 臂落在**命令族不存在**那一类（`recording/tests.rs:986`）。同时派生两条硬要求：`parser-jfr` 对 0.9 的读取面需单独门禁（POC-14 §16 第 7 条）、平台矩阵必须记「无工具」而非「无 JFR」。<br>证据：`poc/reports/data/POC-14-C-arm-jdk8.txt` §1/§3（逐条 rc+原文+bin 目录清单）+ `POC-14-C-arm-jdk8-artifacts.tsv` 的 `head16=464c5200 0000 0009…` + `docs/reports/evidence/P7-JVM-平台矩阵.md` §2 第 1/12 行 + POC-14 §9.7/§15 第 6 条 |
| **D-170** | 计划与 `JPA-03-003` 都假定「非法参数 ⇒ 非零退出码」，据此可只看 rc 分流。实测**两臂对同一非法输入给的返回码相反**：`JFR.start duration=notanumber` 在 21 臂 **rc=0** + `Integer parsing error nanotime value: syntax error`，在 8 臂 **rc=1** + `java.lang.IllegalArgumentException:` 前缀 | 采「**先扫正文针、再看退出码**」：`command.rs` 的 `classify()` 以正文针表为第一判据，rc 只在无针命中时作次要信号；针表含两臂各自的原串（含 `Integer parsing error` 与带异常前缀形）。只信 rc 的直接后果是把 21 臂一次未启动的录制记成成功。<br>证据：`crates/collector-jfr/src/command.rs`（22 条用例，含 3 条真子进程）+ 两臂 `-calls.tsv` 同序号行 + POC-14 §9.7 第 1 条 |
| **D-171** | 计划 §Stage 6 只要求「四操作生命周期 + chunk 落地交接」，但 `JPA-03-003` 的完整能力面还包括 **repository 目录、`RecordingStream` 连续流、事件族清单枚举**三项——后两项需要 attach 侧 `jfc` MBean 或 `jdk.jfr.Recording` API，不是 `jcmd` 能表达的 | 采「**未交付即显式登记，不得留空**」：三处均在代码里写明归属与原因（`policy_templates.rs:33`「repository 的生命周期与配额、事件流的积压与背压按未交付登记」、`recording.rs:874`「目标 repository（需 RecordingStream/repository 命令，本 Stage 未交付）」、`recording.rs:2813`「事件族清单属 `jfr summary` / `parser-jfr`，本 crate 不交付」）。不顺手伪实现是因为一旦有 API 形状就会被下游当成可用面。<br>证据：上述三行 + `recording/tests.rs` 的披露串断言 + POC-14 §12 第 12 条 |
| **D-172** | `JPA-03-003` 说「超预算即拒即审、不得静默降频」，但**没说怎么判一个模板算不算「高频」**——而「降频」恰恰只可能发生在带采样周期的事件族上 | 本 Stage 给出裁定（不是引用）：判据 = 「该模板默认启用的事件族是否含**高频族**（执行采样/内存采样/TLAB 分配/CPULoad 一类带周期开关的族）」。含则 `duration`/`maxsize`/采样频率必须逐项过 `OnlineBudget`，任一项不足即 `BudgetCheck::granted == false` 并附**数字**；不含则只校会话总量。**不得**为了过预算而自动拉长采样间隔。证据：`crates/collector-jfr/src/policy_templates.rs:217`（doc 写明「这是本 Stage 的裁定」）+ 该模块拒算用例（超预算返回拒绝而非降频） |
| **D-173** | 计划 §Stage 6 写授权段用「`security::Capability::HeapDump` + `Approval`/`IssuedToken`」，但架构守护 `collectors_do_not_reach_the_downstream_layers` **禁止 collector 依赖 `jpa-security`** | 采「**消费结论、不重做判定**」：段 1 接收组合根已给出的 `jpa_domain::diagnostic::AuthorizationRef{token_ref, approval_ref, policy_version}` + `two_person_required`/`approvers`/`environment`/`risk_tier`，并只做**一致性检查与披露**（`consistency_gap()`/`disclosures()`：单人审批、审批人重复、生产环境未双人、risk tier 与环境不符各自产具体披露串），不回查 security 的授权表。真正的「未授权即拒」属 §17.5 安全实验（Stage 7）。<br>证据：`crates/collector-jfr/src/heap_dump.rs:41`（模块头裁定）+ `heap_dump/tests.rs` 段 1 共 7 条 + POC-14 §9.8 四段可判性段 |
| **D-174** | 计划只写「执行含 `-all` 开关语义」，未说登记层怎么记。若按**请求标志**回填 `included_garbage`，则「请求写了 `-all` 但臂表不支持而丢弃」的产物会被记成含垃圾对象 | 采「**按实际送出的语句 token 判定**」：`register()` 用 `statement_has_flag(&run.statement, "-all")` 而非 `request.flags.include_garbage`，并在 `handoff_notes()` 里披露「本次 dump 带 `-all`：堆内保留了不可达对象，支配树/retained size 与泄漏结论须按此口径读，不能与不带 `-all` 的历史产物直接比体积」。G 臂实测放大系数 21 **×1.208**、8 **×4.945**——两臂相差 4 倍多 ⇒ 体积不可跨口径比。<br>证据：`crates/collector-jfr/src/heap_dump.rs`（`HeapDumpArtifact::included_garbage` 的 doc + `register()` + `handoff_notes()`）+ 用例 `the_all_artifact_is_registered_from_the_statement_actually_sent`（含反证：臂表丢弃 `-all` 时 `included_garbage == false`）+ `POC-14-G-arm-{jdk21,jdk8}-artifacts.tsv` 的 hprof/hprof-all 两行 |
| **D-175** | 计划隐含「失败原因在回显首行」。实测 21 臂的 `GC.heap_dump` 回显是**两行**——首行 `Dumping heap to <p> …` 只是「开始」声明，真正的拒绝原因在**第二行** `Unable to create <p>: File exists` / `…: No such file or directory`；而 8 臂同一失败只有**一行**裸 `File exists` | 采「**扫全部行找原因针，不按行号取**」：`parse_heap_dump_body()` 逐行匹配并把 `RefusalKind` 判成 `FileExists`/`MissingDirectory`/`MissingArgument`/`UnknownArgument`/`Other` 五类，`EchoShape` 另记两态（`TwoLineWithPathAndBytes` / `BareCreatedOnly`）。只读首行的后果是把 21 臂所有失败读成「已开始＝成功进行中」。<br>证据：`crates/collector-jfr/src/heap_dump.rs`（`RefusalKind` + `EchoShape`）+ `heap_dump/tests.rs` 段 3 的 15 条用例（含两臂各自原文常量 `JDK21_FILE_EXISTS`/`JDK8_FILE_EXISTS`/`JDK21_NO_DIRECTORY`/`JDK8_NO_DIRECTORY`）+ `POC-14-G-arm-{jdk21,jdk8}.txt` §1 |
| **D-176** | 登记层原设计只取产物**头 16 字节**当格式指纹（与 R-70「不入库原始产物」一致）。实测两臂 head16 **完全相同**（`4a4156412050524f46494c4520312e30` = `JAVA PROFILE 1.0`），而真正的代际在第 **19~20** 字节（21 = `2e32` 即 1.0.2，8 = `2e31` 即 1.0.1）——16 字节**判不出代际** | 采「**读满 32 字节并按 NUL 截断**」：`HPROF_HEAD_BYTES = 32`，`HprofVersion::from_head()` 先按版本串的 NUL 终止符截断再比 `1.0.1`/`1.0.2`，长度不足时返回「不足以判定」而不是猜。同时把「head16 会误判」这件事本身固化为反证用例，防止后人为了省字节数改回 16。<br>证据：`crates/collector-jfr/src/heap_dump.rs`（`HPROF_HEAD_BYTES`/`HprofVersion::from_head`）+ 用例 `sixteen_head_bytes_cannot_tell_the_two_generations_apart` + 两臂 §3 的 `od` 双行 hexdump（`00000010: 2e32…` / `00000010: 2e31…`） |
| **D-177** | 计划把 `-all`/`-overwrite`/`-gz=N` 当成一组可用开关写进「执行」段。实测 **8u202 只认 `-all`**：`-overwrite` 与 `-gz=1` 均 rc=1，且回显把**路径本身**当成参数名 —— `Unknown argument '$HOME/Documents' in diagnostic command.`（因为 8 臂不认带 `-` 的开关，把 `GC.heap_dump -overwrite <path>` 里的 `-overwrite` 之后按位置解析错位） | 采「**能力按臂记账 + 丢弃即披露**」：`HeapDumpArm{supports_all, supports_overwrite, supports_gzip, echo_shape, evidence}` 且 `unprobed()` 为默认态（不得按版本号推断），`build_statement()` 丢弃的开关进 `HeapDumpRun::dropped_flags` 并一路带到 `disclosures()`；`-gz` 只在支持臂生成（21 臂实测产真 gzip：1 374 641 B、头 `1f8b0810…`），登记侧 `ArtifactEncoding::{PlainHprof, Gzip}` 按实际字节头判而不按请求判。<br>证据：`crates/collector-jfr/src/heap_dump.rs`（`HeapDumpArm`/`DumpModePolicy`/`ArtifactEncoding`）+ `heap_dump/tests.rs` 的 `JDK8_UNKNOWN_ARGUMENT` 原文用例 + `POC-14-G-arm-{jdk21,jdk8}-calls.tsv` 第 3/5 行 |
| **D-178** | 原假定「诊断产物权限一致」。实测**同两台 JVM 上两类产物权限不同**：Heap Dump 五份文件全 `-rw-------`（**0600**），而 JFR dump 两份全 `-rw-r--r--`（**0644**） | 采「**0600 记为应当、0644 记为风险并披露**」：`DumpModePolicy::from_mode()` 三态（`0o007` → `OwnerOnly`、`0o070` → `GroupReadable`、其余 → `WorldReadable`），`is_acceptable()` 只把 `OwnerOnly` 判为无披露，`WorldReadable` 必须产披露（heap dump 含全部堆内明文，包括口令/令牌）；JFR 臂因此也走同一条判定而不是「反正不是堆」。登记字段 `mode` 原样入库（R-70 允许），使权限成为可审计的产物属性而非事后假设。<br>证据：`crates/collector-jfr/src/heap_dump.rs::DumpModePolicy` + `recording.rs::ArtifactPermissions::from_mode` + 两份 `-artifacts.tsv` 的 mode 列 |
| **D-179** | 「`JFR.configure` 不可用」在两臂都成立（rc=1），若按 rc + 命令名归因会被记成同一件事 | 采「**两级拒绝分开建模**」：21 臂是**参数级** `Unknown argument 'filename' in diagnostic command.`（命令存在、参数名不对），8 臂是**命令级** `Unknown diagnostic command`（整个 `JFR.configure` 在该 JVM 上不可用）。`ArmTable::configure_available` 只表示命令级可用性，参数级另走针表；两者混记会让 21 臂看起来「没有 configure 能力」而实际只是文件名不能在这条命令上设。<br>证据：`POC-14-C-arm-{jdk21,jdk8}.txt` §1 两条原文 + `crates/collector-jfr/src/recording.rs` 的 `ArmTable` + 两臂原文用例 |
| **D-180** | 测量件缺陷：`jfr-arms.sh` 首版用 `printf '%s\n' "${statement}\t${code}\t${dt}"` 落 `-calls.tsv`。**shell 的 `printf` 只展开格式串里的转义，不展开参数里的** ⇒ 四份 TSV 落盘的是字面 `\t`，名为 TSV 实则单列，任何按列解析（含本文件 §9 的 `awk -F'\t'` 普查）都会静默拿到 1 列 | 采「**制表符写进格式串**」：改成 `printf '%s\t%s\t%s\n'`；存量四件用 python 按字面 `\t` 切回三列，**切完逐字段与旧值断等值**（不改任何数字），并在脚本注释里钉这条。同时把「`awk -F'\t' '{print NF}'` 必须等于 3」加进 §9 复算块，使这类静默退化下一轮可被机械检出。<br>证据：`poc/poc-13-jvm-online/jfr-arms.sh:138-140`（修复处注释）+ 本轮 `awk -F'\t'` 普查四件均 NF=3 |
| **D-181** | `JPA-03-003` 与计划都要求「超预算即拒即审，不得静默降频」，但没料到 **JVM 自己会补一个预算**：21 臂 `JFR.start name=jpa-c settings=default`（未给任何 limit）回显 `Started recording 1. No limit specified, using maxsize=250MB as default.` | 采「**目标自补额度视为未受控并判违规**」：本 crate 的 `JFR.start` 语句**必须显式带 `maxsize=`/`duration=`**（由 `policy_templates.rs` 从 `OnlineBudget` 推），若回显出现「自补默认额度」句式则记为披露 + 违规信号——250 MB 远超本 Stage 给单个采集会话的写盘预算，而它是在用户与调用方都没答应的情况下生效的。8 臂同句回显 `No limit (duration/maxsize/maxage) in use.`（**完全无上限**）更严。<br>证据：`POC-14-C-arm-{jdk21,jdk8}.txt` 两条 start 回显原文 + `policy_templates.rs` 的 duration/maxsize 校验用例 |
| **D-182** | 计划把「JFR 开着」当成「能拿到数据」。实测 21 臂 `settings=default` 在「刚 start 就 dump」的窗口里，官方 `jfr summary` 给 `Version: 2.1 / Chunks: 1 / Duration: 1 s`，事件计数有内容的只有 `jdk.NativeLibrary 1050 / jdk.ActiveSetting 720 / jdk.SystemProcess 581 / jdk.BooleanFlag 490 / jdk.Checkpoint 12 / jdk.ThreadDump 2 / jdk.Metadata 1 / jdk.JVMInformation 1`，而 **`jdk.GarbageCollection`、`jdk.CPULoad`、`jdk.ThreadCPULoad`、`jdk.ExecutionSample`、`jdk.ObjectAllocationInNewTLAB` 全为 0** | 采「**dump 前置「录够采样周期」**」：`policy_templates.rs` 把「模板需要至少一个采样周期」写成可测条件（不满足则拒而非交一份空文件），`recording.rs` 的 dump 路径披露 `Duration` 与事件齐全度属 `jfr summary`/`parser-jfr`（接 D-171）。依据：命定式诊断任务如果「先 start 再立刻 dump」，产出的是一份**只有元数据没有症状**的录制，会被下游误读成「目标无 GC 活动」。<br>证据：`POC-14-C-arm-jdk21.txt` §2 的 `jfr summary` 原文表 + POC-14 §9.7 第 4 条与 §13 「刚 start 就 dump」风险行 |
| **D-183** | 计划的状态机以 `name` 为录制键。实测 `name=jpa-c` **可重复 start**：21 臂两次得到 `Started recording 1.`/`Started recording 2.`，8 臂两次得到 `Started recording 1.`/**`Started recording 3.`（跳号）**；且 `JFR.stop` 连发两次两臂都回显 `Stopped recording "jpa-c".` 且 rc=0（第二次是幂等成功还是重复停止，**回显不可区分**） | 采「**name 不作唯一键，编号不作幂等凭据**」：会话侧键用自建的 `recording_id`（由本 crate 分配并记映射），目标返回的编号只作为**披露字段**保留；stop 的幂等只能由本方状态机保证（已停再停不重复发命令），不能从回显推。<br>证据：`POC-14-C-arm-{jdk21,jdk8}.txt` §1 对应四条原文 + `recording.rs` 七态生命周期与 `recording/tests.rs` 的 stop 用例 + POC-14 §9.7「同名可多开」段 |
| **D-184** | 流程事实：C/G 两臂的被测通道是 **JDK 自带的 `jcmd`**，不依赖本项目的任何采集件，理论上 Stage 3 就能跑；本轮把它排在 Stage 6 与对照实现同轮 | 保留同轮（不回填到早期 Stage）但**记为流程偏差**：同轮的唯一好处是取证当场可回测（本文 D-169~D-186 每条都能在实现里找到对应原文用例）；代价是若早期 Stage 的预算模型改动，这些实测结论需重跑。不得把「Stage 6 才测」读成「之前不能测」。<br>证据：`POC-14-实验报告.md` 开头引言第 9~10 行 + §8.1 C/G 两行 |
| **D-185** | `JPA-01-010`/计划要求 `TargetImpact` 记「可能触发多长暂停」。实测只有两个可用数：JVM 自报 `Heap dump file created [… in 0.009 secs]`（**写文件耗时**）与 jcmd 墙钟（21 首次 **219 ms**、8 首次 **493 ms**）——两者**都不是安全点停顿** | 采「**宁缺毋滥 + 双数并列**」：`TargetImpact::estimated_duration_ms` 故意留空并在 `notes` 里写明「耗时未实测，不得拿墙钟或自报值冒充 STW」；`may_pause_target = true` 与 `affected_threads` 仍给（这两项有规范依据）；墙钟与自报值作为**两个独立的实测事实**分开入档而不是取其一。混用的后果：拿 9 ms 会低估 20 倍，拿 219 ms 会冒充停顿。<br>证据：`crates/collector-jfr/src/heap_dump.rs::impact_of_dump()` + `heap_dump/tests.rs` 的 `impact_assessment` 助手与段 3 用例 + POC-14 §12 第 13 条、§16 第 8 条 |
| **D-186** | 「命令返回 rc=0」与「操作成功」被当成同一件事。实测 C/G 两臂共 **8 条 rc=0 的失败**：`JFR.check` 无录制时 `No available recordings.`；stop 后 `JFR.dump` 得 `No recordings to dump from.`（21）/ `Could not find recording "jpa-c".`（8）；`GC.heap_dump` 的 `File exists`、`No such file or directory` 各两臂 —— 全部 **rc=0** | 采「**正文定成败，空态不等于失败也不等于成功**」：`command.rs::classify()` 的针表里同时登「失败正文」与「空态正文」两类，`JcmdOutcome` 区分 `Empty` 与 `Failed`，而调用方（`recording.rs`/`heap_dump.rs`）不得把 `Empty` 映射成「已停止/无副作用」的成功结论；`JFR.stop` 的幂等靠本方状态机（接 D-183）。8 条原文全部入 `command.rs` 针表用例。<br>证据：`crates/collector-jfr/src/command.rs`（22 条用例含 8 条 rc=0 失败正文）+ `POC-14-{C,G}-arm-*-calls.tsv` 的 rc 列 + POC-14 §9.7 第 1 条、§15 第 9 条 |
| **D-187** | 测量件注释缺陷：`chunk_table()` 的首版无条件打印「（差值 N 即「魔数不可用于前进」的实证）」。但 8 臂实测差值为 **0**（链上 1 块、`FLR\0` 出现 1 次）——此时该句**不成立**，真正证「不得按魔数前进」的是另一侧事实（`offset=171866 magic=ABSENT（链在此断开）` 与 `absoluteChunkEnd=171866 < file_size=395864`，即 **224 KB 未被链解释**） | 采「**注释必须分叉**」：改成 `magic_hits != len(chain)` 才写「魔数会多算」，否则写「前进证据在链侧」并附上 `absoluteChunkEnd` vs `file_size` 的具体差额。存量两件只重写该注释行，**数值行逐字保留**（脚本对未变的 `.jfr` 产物重跑后输出与替换行字面一致，已核）。同时修掉脚本头部注释里旧的 `175230/402582` 字节数（那是早期 run 的数，与入档 run3 的 `171866/395864` 不一致）。<br>证据：`poc/poc-13-jvm-online/jfr-arms.sh:100-113`（分叉后的注释）+ `POC-14-C-arm-{jdk21,jdk8}.txt` 的 chunk 表段 + ADR-005 §5 D3/D4 |
| **D-188** | `JPA-07-009 §6.4` 原文「**只换夹具，不换阈值**。若某轮必须调阈值才过，判 FAIL 并回到实现或规范层处理，不得就地改数字」+「阈值来源必须写明（哪份规范、哪次实测、哪个基线轮）」而 `command::tests::a_grandchild_holding_the_pipe_does_not_block_the_caller` 首版**把墙钟 `< 3 s` 当成反证本身**，3 s 又是无来源的魔法数。`P7R6` 增量门里该用例实测 **3.128046084 s** 判红（`test=FAIL(rc=101)`），单跑五轮均 **~0.82 s**；实现下界只有 `READER_JOIN_GRACE` 200 ms × 2 + 轮询 5 ms ≈ 0.41 s，3 s 的 7 倍余量仍被同机并发的调度排队吃光 —— 红因是宿主负载，不是本模块的进程纪律 | 按 §6.4 指的两条出路处置，**不是把数字改大了事**：① **换夹具（主）**——孙进程改成「握着 stdout 写端 + 满 30 s 才落见证文件 `${0}.done`」，用例断言**返回的那一刻见证文件必须还不存在**：`join` 只能在孙进程退出后拿到 EOF，而写文件 happens-before 它退出，退化形状必然让文件先出现 ⇒ 这条判据**与时序无关**，反证义务由它承担；② 再补一条结构披露判据 `reply.stdout.contains("未到 EOF")`（同样与时序无关）；③ **阈值改为可推导量**：墙钟界写成 `CHANNEL_TIMEOUT / 2`（= 5 s），注释给出推导链（失败模式要等满夹具的 30 s、实测 0.82 s ⇒ 6 倍余量吸收调度排队），满足「阈值来源必须写明」；④ **规范回写 `JPA-07-009 §6.4`** 三条新约束（墙钟界不得单独承担反证义务 / 阈值必须是可推导量 / 同机并发干扰源与 4 倍余量下限）。<br>**反证已实测成立**：把 `PipeBuf::drain` 的 `if guard.eof \|\| Instant::now() >= deadline` 临时改成 `if guard.eof`（即退化回「等 EOF」形状）后单跑该用例 → **FAILED**，panic 落在②那条结构断言（`command.rs:1002`），耗时 **31.14 s** —— 正是「一次正常调用被孙进程拖成三十秒」的原形状；还原实现后 **167 passed / 0 failed**。用例基数不变（`command.rs` 仍 22 条 ⇒ 167 与 §9 复算块仍成立）。<br>证据：`crates/collector-jfr/src/command.rs:973-1027`（改后用例）+ MUT 实验的 panic 文案「孙子进程仍握着写端，返回值必须披露未收全而不是静默返回」+ `docs/reports/evidence/POST-DOCS-VERIFY-P7R6.txt`（首跑 FAIL 记录）+ `JPA-07-009 §6.4` 回写三条 + 本文件 §9 Stage 6 复算块的 D-188 断言 |

<!-- Stage 6/7 补登块：D-189~D-220。Stage 6 出口声称已登记到 D-202，实际表盘只到 D-188 ⇒ 见 **PD-63** -->
| **D-189** | 计划 §Stage 7 的 `diagnostics` 依赖表未列 `serde` 与 `jpa-contracts`，而 §20 的 API 面必须返回可序列化结果、且**唯一调度器只住在 `jpa-contracts`**（`jpa-task` 依赖它但不 re-export） | 补这两项依赖而不是绕（绕的结果就是建第二套调度器，违反本 crate 头号裁定）；另补 dev-dep `serde_json` 仅供 `#[serde(other)]` 前向兼容往返——**运行时依赖不落新第三方**（D-116 同族）。证据：`crates/diagnostics/Cargo.toml:36-48` 逐条理由注释 |
| **D-190** | 计划点名 `src/safety.rs`，而 `JPA-05-002 §19.1` 的模块树里没有该文件 | 安全面落 `policy/security.rs`，模块树逐字照 §19.1（10 目录 / 21 叶子文件，不落 `mod.rs`）——凭空加一个 `safety.rs` 等于把「节序逐字取 §19.1」判成可选项。证据：`crates/diagnostics/src/policy.rs:13` 头注释 + `src/lib.rs` 模块表 |
| **D-191** | §19.3 列了**四个** trait，计划只点名前三个 | 按超集实现（含 `MethodEventProcessor`）而不是按点名的子集实现：缺一个就是「规范承诺而无实现」。证据：`crates/diagnostics/src/lib.rs` 映射表行 |
| **D-192** | §19.1 只给 `target/` 目录，未给解析器的类型名 | `TargetResolver` / `TargetQuery` 是**本层定名**，映射表写死在模块头注释里，不得让读者猜哪个规范名对应哪个类型。证据：`crates/diagnostics/src/target/resolver.rs:18` |
| **D-193** | 号位在 Stage 6 起草中被合并进 **D-194**（取消三径与六值本就是同一件事的两面），未单独成立 | **不回填使用**（登记空洞而不是抹平编号），以免后来人拿 `grep D-193` 的零命中当「登记丢失」。本行就是该说明的落盘处 |
| **D-194** | 规范的「三条取消路径」与 `CancelReason` 六值不是一对一，兜底值若被硬塞进某一径就会出现「预算截断被写成用户不要了」这种直接篡改结论 | 采**多对一**映射 `cancellation_route_of()`：三径面问「谁让它停的」（面对用户），六值面问「为什么停」（面对落库与报告）；`Unknown` 保留为 `None` 而不是摊派。证据：`crates/diagnostics/src/policy/security.rs:351` + 用例 `D-194：六值全映射，兜底不被硬塞进某一径` |
| **D-195** | §19.4 的入站帧表没有「装载结果」这一帧，而计划要求「装载失败必须可得上」 | 用 `Agent_OnAttach` 的返回码回报——它会变成 Attach 应答里的 `ERR <reason>`，是唯一既有的同步出口；不新造入站类别（那会把「agent 能反向控制核心」的风险面打开）。证据：`crates/agent-jvmti/src/jvmti_agent.c::jpa_agent_on_attach`（**PD-65 换形**：原先写 `:1826-1834` 行号，agent 正文改动后必然漂移，故一律改锚符号名） + POC-14 §9.9 E3 |
| **D-196** | C 侧无 serde，线格式形状无法由类型系统保证与 Rust 侧一致 | 拿两侧常量钉同一张表：`crates/diagnostics/tests/agent_protocol.rs` 逐字节对账帧头/记录/HELLO/DISCARD/BYE/CANCEL_ACK 偏移，改任一侧即红（8 passed + 5 组故意写反的判红反证）；`receiver.rs` 的 `write_frame` 与 C 侧同源同法。证据：`agent_protocol.rs:15` + `ingestion/receiver.rs:30` + `ingestion.rs:25` |
| **D-197** | 七项业务线程禁令（不许在网络/malloc/阻塞调用上发事）在 C 里无法用类型表达 | 靠「清单 + 源码」钉住的 grep 断言：`BUSINESS_THREAD_PROHIBITIONS: [&str; 7]` 住在 `normalizer.rs`，用例去 grep C 源确认真实落点。证据：`crates/diagnostics/src/ingestion/normalizer.rs:69-74` |
| **D-198** | §19.4 的 `Stop` 帧只给了一个原因字节，而 §19.3 的 `ProbeController::stop(probe_id)` 是**逐探针**的 | 只扩**载荷宽度**不新造传输码：`len==1` 为全局停、`len==9` 为只停一个 id（`cause(1)+method_id(8 LE)`），`CtlKind` 基数不变⇒枚举守护无需改。证据：`receiver.rs` 的 `CtlCommand::StopProbe` + `jvmti_agent.c::flusher_main` 的 `CTL_STOP` 分支（C 侧正文有 `偏差 D-198` 注释就地钉住） + `agent_protocol.rs` 的 Stop 载荷用例 |
| **D-199** | 同名类多 classloader：探针 id 由核心侧经 options 下发且已定死，无法为第二个 loader 再派一个 id | 为**每一个匹配类**都装上探针并共用同一 id（只装第一个会把「另一个 loader 里同样的方法」静默变成没监控到），代价是多 loader 在字典里合并，故新增 `multi-loader=` 计数披露。证据：`jvmti_agent.c` 的 `g_probes_multi_loader`（`resolve_all_pending` 与 `on_class_load` 两处自增） + `log_probe_account` 字段 |
| **D-200** | 两臂 `jvmti.h` 的回调 typedef 不同（是否带 `JNIEnv$`），写死一种形参表就是把手上两臂巧合当普适事实 | `build.rs` 按**目标头文件自己的 typedef** 探测并生成宏（结果编进版本戳 `vt=`）；这种探测不能放运行时，因为它决定的是编译期函数指针类型。证据：`crates/agent-jvmti/build.rs` 的 typedef 探测 + `jvmti_agent.c` 的 `JPA_CB_JNI` / `JPA_CB_JNI_UNUSED` 宏对 |
| **D-201** | 计划要求导出 `Agent_OnLoad/OnAttach/OnUnload`，但 rustc 给 cdylib 传的是 `-Wl,-exported_symbols_list`：不在表内的符号**静默不导出** | C 侧只定内部名 `jpa_agent_on_*`，JVM 要求的三个符号由 `lib.rs` 的 `#[no_mangle] pub extern "C"` 转发；导出表由 `nm -gU` 实测钉住（上一轮就实测过一次「dylib `__text` 为 0、导出表为空」）。证据：`agent-jvmti/src/lib.rs` 的 `#[no_mangle] extern "C"` 转发 + `build.rs` 的导出表 + `jvmti_agent.c::jpa_agent_on_{load,attach,unload}` |
| **D-202** | Rust 无法在运行时枚举本二进制里的 `#[test]` 名 ⇒ 「§17.5 八项都有用例」这句话无人守 | 反过来 grep 文件拿名字对账（`SAFETY_EXPERIMENTS` 表 ↔ `tests/safety_experiments.rs` 的函数名），否则这张表会在某天变成一份假账。证据：`crates/diagnostics/tests/safety_experiments.rs:14-18` |
| **D-203** | 单位用例名写的是「running / cancelling 未取消」，而本层夹具不派发任务，实际走的是 `CancelEffect::Dequeued`——名字与断言不符会让后来人以为 CANCELLING 分支已被验过 | 改名并在注释里钉住分工：排队取消住单位用例，**运行中取消的实证住在 `tests/safety_experiments.rs::exp3_…`**。证据：`crates/diagnostics/src/api/task_api.rs:1632-1637` |
| **D-204** | `stop`/`remove` 的幂等判据如果各处重写一份，就会出现「一个入口幂等、另一个入口重复发」 | 幂等判据与状态机同源：共用 `ProbeState::quiesced`，而不是在 API 层再推一次。证据：`crates/diagnostics/src/probe/lifecycle.rs:459` |
| **D-205** | `jpa-agent-jvmti` 是 `crate-type = ["cdylib"]` 且 `test = false`，集成用例无从链接它 | 协议/禁令对账用例全部住在 `crates/diagnostics`（常量表本来就在 `receiver.rs`/`normalizer.rs`，不必跨 crate 重复一份）。证据：`agent-jvmti/Cargo.toml` + `normalizer.rs:71-73` |
| **D-206** | 「事件顺序」若笼统宣称全局有序就是假承诺 | `block_handoff` 只保证**同线程严格 FIFO**，跨线程顺序不保证且已披露；注释里写的顺序承诺必须有实现对应。证据：`jvmti_agent.c::block_handoff`（同线程 FIFO 承诺写在该函数注释里） + `flusher_main` 交接注释 |
| **D-207** | 预装载时 `log_probe_account` 跑在 `Agent_OnLoad` 里，目标主类还没加载，`pending` 必然是满值——只打一次会让读者把「装载时刻」当成「最终结果」 | 在 **load 与 final 两个时刻各打一次**，E2（无 `-g`）的判据恰好落在 `unsupported` 上，两个时刻各自有名。证据：`jvmti_agent.c::log_probe_account` + 它的 `phase="load"` / `phase="final"` 两个调用点 |
| **D-208** | 「核心侧收到零条事件」有四种完全不同的解释（① 探针未解算、② CLASS_LOAD 回调根本没跑、③ 事件模式没开成功、④ 目标真没调用该方法），只靠帧内容分不开 | 把 `cbs_class_load` / `cbs_entry` / `cbs_exit` 三个回调命中计数与 `mode_fail` / `last_mode_err` 一起打进 stderr，四种解释各有唯一签名。证据：`jvmti_agent.c` 的 `g_cb_class_load` 计数块（正文含 `偏差 **D-208**` 注释） + POC-14 §9.9 E2 行 |
| **D-209** | JVMTI 把 ClassLoad 事件发在类**准备之前**，此时 `GetClassMethods` 返 `JVMTI_ERROR_CLASS_NOT_PREPARED(22)`⇒ 不能当场定论「不支持」也不能无条件重演 | 改成**有界补扫**：100 ms 窗口、最多 16 次，窗口里真的有方法入口才扫（所以受控目标必须忙等而不是 sleep），并披露 `not_ready` / `resolve_retries`；补扫不占业务线程（目标不得把业务线程变成扫描器）。证据：`jvmti_agent.c` 的 `RESOLVE_RETRY_NS` / `RESOLVE_MAX_ATTEMPTS` 常量块、`retry_pending()` + POC-14 §9.9 |
| **D-210** | 实测定了动态装载的上界：`can_generate_method_entry_events` / `…exit_events` 在 `Agent_OnLoad` 里返回 **0（允许）**，在 `Agent_OnAttach` 里返回 **98（CAPABILITY_NOT_SUPPORTED）** | 方法事件追踪只能走**预装载**（E1/E2），E3 动态装载判 `accepted=false` 是**正确行为而不是缺陷**，不得伪装成可用能力（`JPA-01-013`/ADR-008 的「不可得就显式披露」）。证据：POC-14 §9.9 E3 行 + agent stderr `AddCapabilities 失败` |
| **D-211** | 真机 JDK 8（x86_64 under Rosetta 2）四次复现目标 JVM **SIGSEGV**：`_pthread_join+0x180` ← `do_stop+0x229` ← `JvmtiExport::post_vm_death()` ← `before_exit` ← `Threads::destroy_vm()`；而 `phase=final` 账行正常打出 ⇒ 不是数据被踩，是 **join 与线程自己 detach 在退出瞬间竞态** | **退出路径彻底去 join 化**：两个自有线程在入口 `pthread_detach(pthread_self())`（只碰自己的句柄），创建方置 `g_flusher_live/g_reader_live`，`do_stop` 改为 `pthread_cond_broadcast` + **有界等待计数归零**（上界 `THREAD_EXIT_WAIT_MS=500ms`，覆盖 reader 的 200 ms poll 周期），超时就继续退出并把残差打进 stderr（`stop_wait_us=… threads_live=…`）。删掉 `g_flusher_joined/g_reader_joined/g_reader_started/g_threads_started` 四个旧交接量。<br>证据：四份 hs_err 的三帧（含本机路径与环境变量，**不入库**，见 PD-64）+ 同架构最小复现程序 `pthread_create/pthread_join` 返 `rc=0` 且句柄是合法指针（排除「Rosetta 句柄不是指针」的错误判）+ 修复后两臂全绿：`POC-14-E-arm-jdk8`（reps=5）/ `POC-14-E-arm`（reps=7）各 48 条判据零未成立，stderr 均见 `stop_wait_us=2000 threads_live=0` |
| **D-212** | 复测件首版把 macOS `/usr/bin/time -l` 当成 GNU `time -v` 解析（`strip_prefix("real ")`），三臂墙钟/RSS 全部为 `None` | BSD 形制是「**值在前、标签在后**」且一行含多字段⇒重写为 token 流解析（数字 token + 直到下一个数字前的所有 token 即一个标签），只认 real/user/sys/maximum resident set size；GNU 形制故意**不认**（拿不到数就判红，而不是拿假数字）。证据：`poc/poc-14-diag-safety/src/arms.rs::parse_time_output` + 三条单位用例（含 GNU 形制返空的反证） |
| **D-213** | `--out` 按 CWD 解析，从仓库根跑时证据被写进 `<repo>/reports/data/…`（污染产品目录树） | 新增 `anchor_out()`：相对路径统一锚到 `poc/`，并把从仓库根抄来的 `poc/…` 写法归一，绝对路径原样保留。证据：`src/main.rs::anchor_out` + 用例 `relative_out_is_anchored_to_poc_not_cwd`；误写的残留目录已清理（不入库） |
| **D-214** | cost 三臂首版「命中臂」根本未命中：10 万次调用只跑 ~0.1 s，100 ms 补扫窗口来不及，`tracked=0 resolve_retries=1` ⇒ 对比不成立 | 三臂统一先**忙等 400 ms**（跑**未被追踪**的 `tick()`）再跑被计量的 `work()` 循环并自报 `innerNs`；`tick()` 首版写成 `(n^1)&mask` 会在 0/1 振荡使 `busyCalls` 恒为 0/1，改 LCG `n*31+7` 并加独立计数器。证据：`java/TraceTarget.java` 注释 + 判据 `busy_in_actually_ran` / `probe_resolved_before_measured_loop` |
| **D-215** | 单跑数字不可信：同一臂两轮 innerNs 从 94.7 ms 跳到 124.7 ms，命中−不命中增量在 3.8~53.8 ms 之间跳 | 改成多跑取**中位数**入档（`--reps`，默认 5），并把离散度做成判据。首版用 `max ≤ 2×min`，实测 JDK 8 基线三样本 `[9.97, 9.15, 27.98] ms` 被一次机噪判红⇒改为 `median_supported_by_majority`（`abs(s-med) ≤ med/2` 的样本数 ≥ (n+1)/2），护的是双峰而不是单次跑飞（判据换形的完整理由与被判红的原始序列同时入档，见 PD-65）。证据：`arms.rs::median` + 新判据文案 |
| **D-216** | `jdk::locate()` 把 `JAVA_HOME` 排在显式 `--jdk 8` 之前，导致「JDK 8 臂」实际跑在 Temurin 21 arm64 上（dlopen incompatible architecture），而报告里的 `jdk_version` 还是错的 | 候选顺序改为 `POC14_JDK` → `java_home -v <request>` → `JAVA_HOME` → `java_home` → 标准目录，并加 `major_of()`/`satisfies()` 硬过滤：**有显式请求时不得静默降级，宁可 SKIPPED**。证据：`src/jdk.rs::locate` + 两条新用例 |
| **D-217** | JDK 8 的 `javac` 在 `LC_ALL=C` 下用 US-ASCII 平台字符集，带中文注释的夹具直接编译失败（JDK 18+/JEP 400 才默认 UTF-8） | 两臂 `javac` 统一加 `-encoding UTF-8`，而不是把注释改英文（保留注释信息量）。证据：`src/main.rs` 的 `encoding` 闭包 |
| **D-218** | JDK 8 的 `jcmd <pid> JVMTI.agent_load` 返 `Unknown diagnostic command`（该诊断命令 JDK 9+ 才有），E3 在 8 臂被判红 | E3 的 `reason_is_readable` 接受「`Unknown diagnostic command`」作为可读原因**并把 jcmd 原文入证据**；产品侧动态装载仍走 Stage 5 的 Attach API（`AttachBridge`），不拿 jcmd 当能力面。证据：`arms.rs::e3` + POC-14 §9.9 E3 两臂行 |
| **D-219** | 首版 E1 判据要求「必须收到 DISCARD 帧且台账为零」，而 C 侧 flusher 只在 `dropped>0 \|\| staged>0` 时发帧（JDK21 发 1 帧、JDK8 一帧未发，两者都合法）⇒「一条都没丢」反被当成协议缺失 | 判据改为「**收到就必须为零**」（`Option::is_none_or`，写在换行后的方法链上；首版用的 `map_or(true, …)` 在 `-D warnings` 下被 clippy 判为可简化，语义逐字相同但 grep 锚点随之换形），丢弃台账仍逐字段解码（`dropped_total/overflow_total/ring_used/probes_active/caps`）。证据：`src/wire.rs::Discard` + `arms.rs::zero_loss_ledger_reconciles` + `jvmti_agent.c::flusher_main` 里「只在计数动过时发」的 `send_discard` 触发条件 |
| **D-220** | 预热缺失：被测循环 `work()` 在**计时区内**才触发 OSR/C2 编译，基线臂出现量级差 | 计时前先跑 `calls/4` 次预热（只给 cost 三臂，E 臂保持 0 以维持 `records == 2×calls` 对账），并把 `warmCalls` 加进自报行与 `selfreport_matches_calls` 判据；命中臂的期望事件数同步改为 `2×(calls+warm_calls)`（实测 250,000 条全交、`dropped=0`）。证据：`java/TraceTarget.java` + `src/agent.rs::Plan.warm_calls` + `arms.rs::expect_records` |
| **D-221** | `JPA-07-009 §7.3` 与 R-70 要求归档前洗白，而 `15-redact-scan` 的洗白发生在 `run_step` 这一层——**E 臂的 `java-*.err` 是子进程直接重定向落盘的**（`-agentpath:` 回显与 JVM 的 `A JVM TI agent has been loaded dynamically (…)` 警告带完整绝对路径），从不经过门禁的日志管道；且门禁只扫本次 RUN_DIR，**证据件入仓后不会被重扫** | 脱敏下沉到**测量件自己的写盘出口**：`poc-14-diag-safety` 在写完所有臂、写报告之前跑 `redact_tree(out_dir)`，并对 JSON 序列化结果再洗一道；规则与 `quality-gate.sh` 的 `REDACT_RULES` 逐字对齐（`/Users/<段>` → 字面 `$HOME`，后半段保留）并有五条用例钉住终止符集合与幂等性。**不采用「先归档再 sed 一次」的写法**（PD-60 同族：失败路径会绕过事后洗白）。<br>证据：`poc/poc-14-diag-safety/src/main.rs` 的 `redact`/`redact_tree` + 5 条用例（正向/终止符/不动性/幂等/UTF-8）+ 本轮存量两件就地洗后 `grep -rc '/Users/'` 两目录共 **0** 命中 |
| **D-222** | 计划 §Stage 7 与 §Stage 4/5/6 的先例都把 POC-14 的证据写成单文件（`POC-14-{C,G}-arm-{jdk21,jdk8}.txt`），而 E 臂有**逐样本的 `time -l` 输出 + 逐样本 java stdout/stderr + 一份汇总 JSON**（两目录共 **127** 件文本，77 + 50，另有 4 件 `.class`），挤进一个 `.txt` 就失去「中位数可回溯到原始样本」的能力 | 采目录形态 `poc/reports/data/POC-14-E-arm{,-jdk8}/`，文件名为 `time-<arm>-<i>.txt` / `java-<arm>-<i>.{out,err}` / `POC-14-E-arm.json`。代价当场暴露：`scan_archive` 的 `[[ -f ]] \|\| continue` 会整族跳过目录 ⇒ 同步修门禁（见 **PD-66**）。`.class` 产物不入库面（`tests/fixtures` 已有同类约定）由扫描面的 `! -name '*.class'` 排除。<br>证据：`poc/reports/data/POC-14-E-arm{,-jdk8}/` + `scripts/quality-gate.sh` 的 `scan_archive` 展开段 + 实测两目录展开共 **127** 件文本（首版把整个 `POC-1[34]-*` 族展开后的 **167** 件误记成 E 臂自己的件数，现由 §9 Stage 7 复算块的 77/50 逐目录断言钉住） |
| **D-223** | 接 P6 挂账 **D-92**「不建 `collector-otel`」在 Stage 1 已建档但零交付，而计划 §Stage 8 要求「请求体原样落 `raw_artifact`」——`collector-core::contract::ArtifactKind` 只有四值 + `Unknown` 兜底，OTLP 载荷无处可归 | 补第六值 **`ArtifactKind::OtlpExport`** 而不是复用 `Unknown`：`Unknown` 的语义是「兜底位，出现即必须披露」，把已判定的 OTLP 塞进去等于把「我们知道这是什么」写成「我们不知道」。`lifecycle::scope_tag` 同步给 `OTLP_EXPORT` 标签，**旧四类的标签逐字未动** ⇒ 已有幂等台账的 `request_id` 指纹不因本行漂移。`is_high_cost()` 仍只对 `HeapDump` 为真（OTLP 接收不改目标 JVM 状态，不该要求授权段）。证据：`crates/collector-core/src/contract.rs` 的 `ALL: [ArtifactKind; 6]` + `artifact_kind_marks_only_heap_dump_as_high_cost` + `crates/collector-core/src/lifecycle.rs:565` 起 |
| **D-224** | §14.1「必须配置」十条的**归属层**规范没写，首版按「接收侧落 5 条」起草，但其中「最大批量数据点数量」在本层根本数不出来（只有解开 protobuf 才知道一批有几个点） | 重定为**四条落接收侧 / 六条交 `parser-otel`**：接收侧落第 1、2、9、10 条（请求体大小、并发请求数、队列长度、接收速率），第 3~8 条点名交解码侧。另**自加两条护栏并单列**（`max_header_bytes`、`max_batches_per_session`）——前者是「HTTP 行解析没有上限就是无界读」，后者是第 8 条的接收侧近似（按批不按点），两者**都不得混进 §14.1 的十条计数**。`owned_controls()` 返回 4 行、`extra_guards()` 返回 2 行、`effective_limits()` 返回拼接后的 6 行，披露文案里两行分开写。证据：`crates/collector-otel/src/config.rs` 的 `LIMIT_TABLE` 与三个方法 + `tests/otlp_surface.rs::the_limit_table_is_the_spec_section_14_1_bullet_list`（条目与顺序与规范 §14.1 十条逐字一致、`Receiver` 归属恰为 4） |
| **D-225** | 接收侧体积上限若贴解析侧 `MAX_LEN`（P6 **D-93** 的 16 MiB）配置，会出现「收得下而解不开」——数据以 200 的姿态失踪 | `DEFAULT_MAX_BODY_BYTES = 5 MiB`，并在 `validate()` 里把 **`max_body_bytes > PARSER_CEILING_BYTES` 判为拒绝**（理由原文写进错误串）。这是一条**跨 crate 的数值不变量**，只靠注释会在下一轮改动中静默失效。证据：`config.rs` 的 `PARSER_CEILING_BYTES` 与 `validate` 第二段 + 相应用例 |
| **D-226** | 计划 §Stage 8 第 3 条「只监听 `127.0.0.1`，端口 0 起 + 实际端口回读；监听失败给 `UNAVAILABLE` 不静默」——`TcpListener::bind` 的失败形状有权限、地址族、端口占用三种，全部要能归因 | `validate()` 第一道即 `binds_loopback_only()`（非回环直接拒，理由引 `JPA-05-001 §12`）；`start()` 失败路径三件一起发生：返回带 `UNAVAILABLE` 前缀的 `Err`、`ReceiverState::Failed` 落状态、stderr 留原文。**不自动换端口重试**（那会让「实际端口回读」变成不可信结论）。`ReceiverState::Failed(_).quality()` 映射到 `Unavailable`。证据：`receiver.rs` 的 `start` 失败分支 + `receiver_state_labels_map_one_to_one_onto_quality_states` |
| **D-227** | gRPC receiver 与 TLS 都不做（口径 **O4**：不引 tonic/prost/hyper/axum），但「不交付」与「不存在」在报告里必须分开写 | 采**强制披露**：`ReceiverConfig::disclosures()` 固定成行说明「只接 OTLP/HTTP、gRPC 需 HTTP/2 + protobuf 代码生成故未交付、TLS 未交付且只绑回环不等于已具备传输安全、解码在 parser-otel」四件，`preflight` 的 `ProceedWith` 文案必须含这三段（用例 `preflight_is_side_effect_free_and_carries_the_three_forced_disclosures` 逐条断 `contains("gRPC")`/`("TLS")`/`("parser-otel")`） |
| **D-228** | §4.2 要求支持 Trace/Metrics/Logs 三个 Export 接口而本轮只交 Traces。三种处置里「其余路径一律 404」让客户端分不出「你不支持」与「你打错了」且服务端零证据；「接了静默丢」正是 P6 钉过的形状 | 采**接了、按信号计数、回 501（不可重试）**：`SignalCounts::record` 逐信号计数、`unsupported_total()` 沿用 P6 **D-94** 口径，501 响应体携带与解码侧**同值**的 `otlp-signal-unsupported`。且不读体——读了也只是丢弃，那会把 §14.1 第 1 条的体积上限变成内存压力；未读字节计入 `discarded_body_bytes`。`/v1/traces/x` 判 `Unknown` 而不做前缀宽松匹配。证据：`signals.rs` 模块头 + `http.rs::Response::unsupported_signal` + `tests/otlp_surface.rs::metrics_and_logs_arrivals_answer_501_once_each_and_are_counted`（真实 TCP 往返，断言 501 条数 == `unsupported_total()`） |
| **D-229** | 计划 §Stage 8 原文「分块传输明确拒绝」，但 `Transfer-Encoding` 的真实风险不止 chunked：`Content-Length` 与 `Transfer-Encoding` 共存、多个不等值 `Content-Length` 都是请求走私形状 | 三个独立码：`otlp-chunked-not-supported`、`otlp-conflicting-framing`、`otlp-conflicting-content-length`；`Content-Length` 缺失走 `otlp-length-required`（OTLP/HTTP 导出必须可判定长度），非十进制走 `otlp-invalid-content-length`。**先拒后读**：声明体积超上限时一字节体都不读。证据：`http.rs::HeadError::code()` 的 16 个 arms + `oversized_declared_body_is_refused_before_allocation` |
| **D-230** | 客户端普遍带 `Content-Encoding: gzip`，本层无压缩依赖（口径 O4 不引 flate2） | **不解压、原样落盘 + 告警码** `otlp-content-encoding-passthrough`：把字节当事实交出去比在本层解压更安全（解码侧才具备判断「这份 protobuf 是否被压过」的依据）。同时在 §14.1 第 1 条按**线上字节**判上限，不按解压后判。证据：`CompatWarning::code()` + `artifact.rs` 的 `encoding_label` |
| **D-231** | §4.4 四项必录里的「Protobuf Schema 版本」在本层**逻辑上拿不到**（OTLP 的 protobuf 包不自述版本，且 collector 不解码） | 保留 `schema_version: None` 并**强制成行披露**（`ProtocolCompat::disclosures()` 第二行说明「只能由 parser-otel 按字段形态推断」）。`recorded_fields()` 恒为 3、`IngestionFacts::missing()` 恒为 3（Parser/Normalizer/Schema 三个版本），把一个「必然为空」写成常量而不是运行时统计，好让 Stage 9 报告不会把它数成数据质量缺陷。填 `"v1"` 就是无中生有。证据：`artifact.rs` 模块头的四项表 + `protocol_facts_keep_the_schema_version_blank_on_purpose` |
| **D-232** | `raw_artifact.mode` 首版填标签 `"RAW"`（取自 §4.2「不可覆盖」的措辞），而 `crates/storage/src/raw/artifact.rs` 把该列定义为**八进制权限位文本**（`READONLY_MODE = 0o444`、`mode_bits()` 按八进制解析、`is_read_only()` 由它判定） | 本层该列**留空**并被 `blank_columns()` 点名，交落库侧用 `storage::raw::mode_of(path)` 补。填一个看上去能过的标签会让 `mode_bits()` 返回 `None` ⇒ `is_read_only()` 恒假 ⇒ `doctor` 把只读资产报成「权限不可核对」，而这条链路在单元测试里完全看不见。由 `tests/otlp_surface.rs::the_mode_column_is_octal_permission_bits_not_a_source_label` 读 storage 源码钉住该列语义（storage 侧改口径即判红）。**这是跨 crate 对账直接抓到的真缺陷** |
| **D-233** | §4.2「原始资产登记不可覆盖」原先只是注释；`write_payload` 用 `std::fs::write`，同 `(session_id, seq)` 的第二写会就地覆盖前一批 | 改 `OpenOptions::new().write(true).create_new(true)`：路径已存在 ⇒ 报 `otlp-*` 之外的 `invalid_input`（文案含「按 §4.2 不可覆盖」）而**不删不改原文件**。否则磁盘躺着后一批字节、台账记的是前一批 `received_at` 与体积，两者事后无从区分。写失败与短写路径仍 `remove_file` 收掉半成品。证据：`artifact.rs::a_second_write_to_the_same_path_is_refused_not_an_overwrite`（断原字节未被改动） |
| **D-234** | `collector-core::lifecycle::SessionLedger::record_artifact` 是**布尔闸**（`if entry.artifacts > 0 { return Ok(false) }`），而 OTLP 一个会话按设计会收多批 | 批数由 `SessionSlot.seq` 承载并逐批递增，**只有首批登记台账**；`record_artifact` 返回 false 不判错、不改质量态。这是 P5/P6 已有的形态（同一闸在 collector-jfr 的 chunk 交接处也是这么用的），登记为偏差是为了防止 Stage 9 把「台账只有一条」读成「只收到一批」。证据：`adapter.rs::drain_and_record` + `the_row_projection_keeps_all_ten_columns_in_order` |
| **D-235** | §5.5 的「二次身份校验」在 OTLP **推送**面无对象：没有可校验的目标 JVM，`request.target` 与到达的 Resource 是否同源本层无从判断（判断需要解码） | `preflight` **不**以 `request.preflight_ok()` 作闸，改为逐条判 scope/adapter 身份 + 磁盘水位 + 第二监听面 + 幂等台账四段。理由写在该函数注释里，避免下一轮「补个 preflight_ok 更合规」把它改错。证据：`adapter.rs::preflight` 首段注释 |
| **D-236** | 首版按直觉写了 `QualityState::Partial` / `Complete`——**该枚举没有这两个值**（真值集七项：Unknown/Unavailable/Conflicted/UserProvided/Inferred/Observed/Verified，`crates/kernel/src/quality.rs:15-31`） | 本层只用三值并给出可判的划分：有载荷 ⇒ `Observed`（直读网络字节、未经第二来源交叉验证）；空且会话已终局 ⇒ `Unavailable`（不是「还不知道」而是「确实没有」）；空且未终局 ⇒ `Unknown`。**丢批次不改质量态**——那是 `completeness` 与 `dropped` 的职责，混用会出现「quality 说不可得而 artifacts 里躺着三份载荷」的自相矛盾证据。证据：`adapter.rs::build_result` 的三段注释与分支 |
| **D-237** | 首版 `request_stop()` 直接置 `stop`，而 accept 循环的 `while !stop` 会退出并 drop listener ⇒ 后续客户端拿 `ECONNREFUSED`，与 §14.2「背压必须是 Retryable Error」矛盾 | 拆成**两个原子量**：`pause`（会话批数上限用尽时置位，accept 继续但一律 503 + `Retry-After`，队列内已收批次仍可被 `poll` 取走）与 `stop`（`shutdown` 置位，accept 退出、监听面消失）。`dispatch` 的拒绝条件写作 `stop \|\| paused()`。用例 `request_stop_answers_503_but_keeps_the_queued_batches` 断这四件事同时成立。 |
| **D-238** | **macOS/BSD 上 accepted socket 继承监听套接字的非阻塞标志**（Linux 不继承）。不在 accept 后关掉，读头的 `read` 会立即以 `WouldBlock` 返回而被当成「体不完整」，每条导出都吃 400 | accept 后第一件事 `stream.set_nonblocking(false)`，失败即挂掉该连接且**不计入 requests**（避免丢弃口径分歧）；本层超时一律用 `set_read_timeout`/`set_write_timeout` 表达，不用非阻塞轮询。监听套接字本身的非阻塞仍保留（accept 空转要 `ACCEPT_POLL`）。证据：`receiver.rs::accept_loop` 的注释与该调用位置 |
| **D-239** | **TCP 不分消息边界**：`read_head` 读到 `\r\n\r\n` 时缓冲区里往往已带一批体字节，旧实现直接丢弃该缓冲去 `read_body`，出现「声明 4 字节而实收 0」的 400 假拒 | `read_head` 改为返回 `(head, primed)`（`buf.split_off(len)` 交出过读部分），`dispatch` 与 `read_body` 全程携带 `primed` 续读。回归用例 `a_body_that_arrives_with_the_head_is_not_lost` 锁定这件事——它在 Linux 上大概率不会暴露，是一个只在回环 + 小包场景才出现的真缺陷 |
| **D-240** | 并发额度是 `max_concurrent_requests` 硬顶，而一次处理里任何 panic 都会跳过后面的 `fetch_sub` ⇒ 泄漏的计数会把顶永久占住，后续每个到达只能拿 503 | 归还做成 `struct ActiveGuard(Arc<Shared>)` + `impl Drop`。同时线程启动失败分支（唯一「交出所有权且不可逆」的动作之前）先 `try_clone()` 一份套接字，才能在无所有权的情况下把 503 写回去并计数，而不是静默吃掉连接 |
| **D-241** | 预检的磁盘水位走 `kernel::procres` 的 statvfs，而产物目录正常是在**首批落盘时才建**的——直接把目录交给 statvfs 会得到「目录还没建 ⇒ 预检拒绝」这个假结论 | 新增 `disk_probe_path()` 取**最近已存在的祖先**（祖先同文件系统，可用空间等同），既不建目录也不跳过探测。用例 `the_disk_probe_walks_to_an_existing_ancestor_without_creating_anything` 同时断两件事：结论可用、`artifact_dir.exists() == false`（预检无副作用）。 |
| **D-242** | 产物级披露（§4.4 四项、头部推断、空批、摘要缺位）首版在 `stop()` 里补，而 `Collector::poll` 才是登记时刻；且 `stop()` 里 `slot.artifacts.extend(written)` 与 `drain_and_record` 内部的 extend **重复登记同一批**（台账出现两份同名 `-000000.pb`） | 披露随登记时刻走：`drain_and_record` 每批 `reasons.extend(artifact.disclosures())`；`stop()` 只解构 `(_, reasons)` 不再 extend。反证两条：`assert_eq!(result.artifacts.len(), 1)` 钉住停止不重登；`a_head_warning…` 改为断言 **poll** 结果的 reasons。因 `CollectionResult.artifacts` 只有 `ArtifactRef`（问不到告警与 HTTP 版本），另开公共口子 **`OtelCollector::recorded_artifacts(request_id)`** 供 Stage 9 取产物级事实 |
| **D-243** | issue 码原先散在 `http.rs` 的 `with_code(...)` 与两个 `code()` 的 arms 里（含 3 个只在 `adapter.rs` 出现过的会话面码），「本层到底会说出哪些码」只能靠通读源码回答，而 Stage 9 的报告与审计要按码归类 | 全部收进 **`signals::ISSUE_CATALOG: [(&str, &str); 27]`**（说明 + 码值）并让源码只引常量。`tests/otlp_surface.rs` 三条用例钉住：每个声明的 `ISSUE_*` 必在表内且符合 `otlp-<kebab>` 形状；本层五个源文件不得出现**绕过表的码字面量**；与 `parser-otel::otlp_issue` 的九个码**只共享 `otlp-signal-unsupported` 一个**（同字面值），其余一律不得重名（否则一个码指两件事）。变异复验：改 `ISSUE_SIGNAL_UNSUPPORTED` 一个字 ⇒ 三条同时判红 |
| **D-244** | 计划 §Stage 8 只要求「接 OTLP/HTTP」，没要求拿真的 OpenTelemetry SDK 客户端打一次。而本仓库无网且口径 **O4** 禁止引 `opentelemetry-proto`/tonic ⇒ **本轮未用真 SDK 客户端验过互操作**，只验过按 RFC 9110/9112 手写的 HTTP 字节形状 | 不做“看起来互通过了”的伪证：接收侧的可验证面改由**真实 TCP 往返 + 逐字节手造头部** 承担（18 条 adapter 用例 + 8 条对账用例，其中包含 chunked/走私/obs-fold/过读等对抗形状），并把「未与官方 SDK 做互操作实测」逐字写进 POC-13 §19 的**第四条限制**。获得依赖后的 SDK 互操作臂属 P8+ 增量（同 **D-107/O6** 的处理方向）。证据：`crates/collector-otel/tests/otlp_surface.rs::metrics_and_logs_arrivals_answer_501_once_each_and_are_counted` + `poc/reports/POC-13-实验报告.md` §19 |
| **D-245** | Stage 8 的 P7R8 全量轮里，**Stage 6 建的 `collector-jfr::command` 出现一处与本轮代码无关的红项**：`a_real_subprocess_reply_is_captured_and_classified` 拿到的正文带了一行 `<jcmd stdout 在 200ms 内未到 EOF>`。根因不是纪律而是**常数定性错了**：`READER_JOIN_GRACE = 200 ms` 被当作“多快返回”的性能预算写，而它实际决的是“能不能把完整正文当证据”——全 workspace 并发跑时读线程光拿到调度就要几百 ms，于是正常回复被误标成未收全。定向跑（`-p jpa-collector-jfr`）永远不重现，因为它测的是空载宿主 | 定性改判为**正确性预算**：常数抬到 2 s，且两条管道共用**一个**截止点（各自一份会把最坏等待翻倍，而 `a_real_subprocess_timeout_kills_and_reaps_the_child` 的 5 s 上界是按总等待算的）；孙进程握管的挂死反证仍成立——其两条判据本来与时序无关（拒单披露 + 见证文件顺序），而 2 s ≪ 夹具的 30 s。**`collector-attach::transport:53` 与 `collector-jmx::transport:49` 的同名常数本轮不改**：它们只出现在 `Drop` 里决定 `note_leaked_reader()` 计数，误判代价是一个计数 tick 而不是证据正文失真；已写进 Stage 9 终审计清单而非默默留下。证据：`crates/collector-jfr/src/command.rs:50` 起的常数文档 + `a_real_subprocess_reply_is_captured_and_classified` 新增的反证断言 + `docs/reports/evidence/POST-DOCS-VERIFY-P7R8-test.log` 首跑的 `left: … 未到 EOF …` 原文（与 **D-188** 同一类，但 D-188 改的是用例阈值、本行改的是生产常数） |
| **D-246** | 口径 **O4** 写的是「零新增外部依赖」，而本轮 `Cargo.lock` 确实多了一行：`jpa-collector-otel` 的 `[dev-dependencies]` 加了 `serde_json`（响应体是 JSON，手拼字符串断言等于没断，PD-75 同族）。它不是新 crate（workspace 早已在用），但「lock 文件零变化」与「零新增外部依赖」是两个说法 | 把口径说清：**运行面依赖零新增**（`[dependencies]` 只列 kernel / domain / collector-core / tokio，全部是既有成员），**开发面新增一条既有 crate 的依赖边**（不升版、不拉新包、无网可解）。报告与清单里不得把本行读成「一个字节都没动 lock」。证据：`git diff Cargo.lock` 的 `+1` 行（`+ "serde_json"`）+ `crates/collector-otel/Cargo.toml` 的 `[dev-dependencies]` 注释 + §9 Stage 8 复算块的 `depsjpa == 3` 断言 |
| **D-247** | 计划 §Stage 9.2 只写「新增 `monitoring.rs` / `diagnostics.rs` 两节（JSON + Markdown）」，**未规定这两节挂哪个 CLI 入口、用什么旋钮选视图**。而监控有三份 service 报告（sample/watch/series），一个 `report monitoring` 命令必须决定渲染哪一份 | 定为 **`jpa report monitoring [--view sample\|watch\|series] <pid> [--replay PATH] [--format FMT] [--out PATH]`**，`--view` 缺省 `sample`；未知 view 判 `UsageError`（退出码 2）而不是静默回退 sample。报告体仍住 `crates/application/src/report/monitoring.rs` 的 `MonitorReport`（`kind = "jpa-monitor-report"`），入口层不碰任何 collector——与 `report gc` 同构。证据：`crates/app-cli/src/main.rs` 的 `ReportCommand::Monitoring` 分支 + `report/monitoring.rs` 的 `MonitorReport::{sample,watch,series}` + `online.rs::report_monitoring_json_is_a_single_monitor_report_document` |
| **D-248** | 计划 §Stage 9.1 要求 monitor 三命令「用录制夹具与假 bridge，不依赖真 JVM，CI 无 JDK 也必须全绿」，但没写**真进程臂在无 JDK 环境下的正确行为**——是起一个注定失败的子进程、还是明确拒绝 | `MonitorSource::Live` 在 `JPA_JAVA_HOME`/`JPA_BRIDGE_CLASSES` 缺失或 `java -version` 实校不过时**直接返回 `Err(ConfigError)`**（退出码 3），绝不静默起半个进程（`JPA-03-002 §15.7` 要求桥宿主经实校，在线真 JVM 臂按计划风险表归 PoC 二进制）。CI 走 `Replay` 全绿，`monitor_without_jdk_is_a_clean_error_not_a_panic` 钉住「无 JDK ⇒ 单一 JSON 错误信封、非 panic、非零退出」。证据：`monitor_service.rs::live_factory` 的入口判空 + 该黑盒用例 |
| **D-249** | `monitor watch --rounds N --interval M` 里，`M` **只压六个定时组的间隔**（`SamplingGroup::ALL.filter(!is_on_demand)`），不动按需面；叠加 §8.1 调度与 §8.4 背压，**实际完成轮次 `rounds_polled` 可能 `<` 请求的 `rounds`**——这不是失败而是调度事实 | 报告如实披露 `rounds_polled` 与 `rounds_requested` 两个数，`interval_ms == 0` 时用 `JmxConfig` 默认间隔（通常只出首轮，**不用假数据凑满 N 轮**）。`MonitorWatchReport`/`MonitorSeriesReport` 都带 `rounds_requested` 与 `rounds_polled` 双字段，Markdown 里 `完成轮次 = 实际（请求 N）`。证据：`monitor_service.rs::collect` 的 `interval_overrides` 过滤 + `Summary::of` 的 partial 判定 + `report/monitoring.rs` 的 `rounds_requested()` |
| **D-250** | 录制夹具是**静态 JSON**，而 §7.6 第 4 条的身份复核会让适配器每轮从 `Runtime#Uptime` 反推 `started_at` 与握手 `target_started_at_ms` 比对——若夹具里 `Uptime` 是写死的常数，`inferred = now - uptime` 与握手值必然对不上，回放会被误判成 `IdentityChanged`（退出码 4），一次点不落 | `replay_factory` 对 `java.lang:type=Runtime` 的 `Uptime` **动态改写为 `now_ms - target_started_at_ms`**，使「本轮时刻 − Uptime ≈ 握手启动时刻」恒成立；`GET_INFO` 同步回显被请求的 PID。这是**回放臂的自洽处理，不改生产 adapter 的身份复核**。证据：`monitor_service.rs::replay_factory` 的 `Runtime#Uptime` 覆盖段 + `the_three_monitor_commands_replay_the_recorded_jmx_session`（首跑曾因该缺陷退 4、修后产 11 点） |
| **D-251** | 计划 §Stage 9.1 对 `jpa diagnose` 六命令的硬要求只有一条能在 CI 稳定验证：「**未授权 / 超预算一律非零退出码 + 审计引用 ID 打印**」。但真机采集（attach 起 jcmd、jfr dump、agent 装载）在无 JDK 的 CI 里根本跑不起来，且计划风险表 + 明确不做清单已把真机在线臂归 PoC-13/14 二进制 | `diagnostic_service::diagnose` **只做闸门判定 + 审计落账，不 spawn 任何进程**：复用 Stage 7 的 `SafetyGate::admit()`（八要素一次跑齐、不因某条拒绝提前返回），把结论折成退出码（取判红要素自己的 `SafetyElement::exit_code`）与 `AuditRef.event_ref`。授权接 `jpa_security::DenyAllAuthorization`（§17.3 默认拒绝）——未接外部授权签发前一律在权限验证环判红，这正是最安全且可稳定断言的默认。真机采集臂属 PoC 二进制。证据：`diagnostic_service.rs` 的 `from_service`/`fold` + `an_unauthorized_diagnose_is_refused_with_a_nonzero_code_and_audit_ref` + 黑盒 `all_six_diagnose_commands_are_reachable_and_refused_without_jdk` |
| **D-252** | 默认拒绝下，任何诊断命令**先挂在权限验证这一环**——若只测这一环，无法证明「超预算」「高影响未评估」这些后续要素真的接了线（`admit` 不提前返回，但断言只看到第一条就够绿） | 单测 `an_over_budget_diagnose_refuses_at_the_resource_budget_element` 交一个 `max_event_rate = 1e9`（超 `OnlineBudget` 全局上限），断言 `RESOURCE_BUDGET` **出现在 refusals 数组里**（而非只是首条）——用「八条一次跑齐」这一纪律本身来反证每一环都接了线。生产装配若要放行真机，由外部注入 `GrantAll` 型 `Authorization`（本层留 `with_authorization` 注入口）。证据：`diagnostic_service.rs::with_authorization` + 该单测 + 黑盒 `an_over_budget_diagnose_refuses_at_resource_budget` |
| **D-253** | `jpa diagnose cancel` 与 `jfr-stop` 没有各自独立的 §17.3 能力值：`cancel` 撤的是**已建立的会话**、`jfr-stop` 收敛的是**已起的录制**，二者都不新增一类攻击面，但闸门输入必须落一个 `Capability` | `cancel → Capability::AttachToJvm`（撤会话即控制已 attach 的目标）、`jfr-stop → Capability::StartJfrRecording`（与 `jfr-start` 共用录制生命周期能力，停止不是一次新的高危授予）。`severity` 相应取 `Negligible`/`Low`（收敛动作），`requires_approval()` 据 `severity×capability` 自动下调，不谎报为高危。这是**能力枚举只有 9 值、命令有 6 条**这一基数差下的显式映射，非兜底。证据：`diagnostic_service.rs::DiagnosticOperation::{capability,severity}` + `the_six_operations_are_the_six_cli_commands` |
| **D-254** | 计划 §Stage 9.3 写「`poc/poc-18-cross-platform/` **或等价脚本**」，且 POC-18 的产物是**编译面矩阵**（无运行时数据、无 JVM 起停）——若强行建一个 cargo crate 反而要给它编造一个 `main` 与假指标 | 采**等价脚本** `poc/poc-18-cross-platform/run-matrix.sh`（`exec </dev/null` + `LC_ALL=C`，逐 target `cargo check --offline`），原始日志落 `poc/reports/data/poc-18/matrix.log`，结论写 `POC-18-实验报告.md`。**不**向 `poc/Cargo.toml` members 加成员（矩阵不需可执行件）。证据：`run-matrix.sh` 的 `check_target` 四态分类 + matrix.log 的 `^RESULT` 行 |
| **D-255** | 计划 §Stage 9.3 明确「Linux target 未安装且无网 ⇒ 记『未验证』，不得记『通过』」，但没规定** Windows 仅 `cargo check` 时 native 依赖（`libsqlite3-sys` 的 `cc`）缺工具链失败**该记什么——二态 PASS/FAIL 会把「工具链缺失」误判成「代码写错」 | 分类器采**四态**：`CHECK-PASS` / `CHECK-BLOCKED`（本轮块内命中 `error occurred in cc-rs` ⇒ 原生 C 工具链缺失，非代码错误）/ `CHECK-FAIL`（真实编译错误）/ `UNVERIFIED`（target 未安装）。Windows 实测落 `CHECK-BLOCKED`，**既不粉饰成 PASS、也不谎报成 FAIL**。证据：`run-matrix.sh` 的 `tail -n +$start | grep cc-rs` 分叉 + matrix.log line 127 `RESULT x86_64-pc-windows-msvc = CHECK-BLOCKED` |

---

## 6. 纪律偏差（**PD-31 起**）

| 编号 | 现象 | 证据件 | 防再犯措施 |
|---|---|---|---|
| **PD-31** | **P6 补 GAP-1 时只改了两处判定行，`JPA-P0-001` 自己的 §1 系列表（仍写「JPA-04 11 有效 / 91.7%」）、合计行（仍写「85 文件 / 84 有效」）、§3 引用关系、mermaid 图四处均未同步**——同一事实在同一份文档里维护了四个副本 | 本轮 Stage 0.1 实测（校正前值见 `git diff` 的 `docs/reports/JPA-P0-001-规范完整性审查报告.md`） | 已就地四处校正并写明「P6 只改判定行漏改本表」；**新纪律落进 `JPA-07-009 §7.4`**：改判定时必须 grep 该编号在**全文所有出现处**并逐处同步，不得只改主判定行 |
| **PD-32** | **计划起草时引用了不存在的枚举变体名**（`UnavailableReason::EnvironmentRestricted`，§5 D-113）；起草阶段未回代码核对词表 | 本文件 §5 D-113 + `crates/domain/src/capability.rs:38-55` | `JPA-07-009 §4.2` 第 2 条已要求期望值回代码复算；本轮把它扩展到**文档里出现的类型名/变体名也算待核对象**，Stage 2 落码前对计划点名的每个类型名跑一遍 `grep -rn` 存亡核 |
| **PD-33** | **计划 Stage 1 的架构守护「六处必改」中第 3 条要求「从 `cargo tree` 侧证 `jpa-agent-jvmti` 不出现在任何 rlib 依赖图」，但 Stage 0 阶段该 crate 尚未建档，无 tree 可证**——把「未来才能跑的断言」写成了入口条件 | 本文件 §8 出口门（该条改挂 Stage 1 出口，非 Stage 0） | 入口文档只列**当前可判定**的出口条件；需要新 crate 才能成立的断言一律写进对应 Stage 的出口，不塞进 Stage 0 凑门禁步数 |
| **PD-34** | **计划把「tokio `process` feature 能否离线解析」的结论留给 Stage 3 的偏差记录，但该判定只需一次 `cargo check` 就可在 Stage 1 得出**——延后判定会让 Stage 3 的 `bridge.rs` 设计建立在一个未验的分支上 | 本文件 §5 **D-112** 的改判已在 Stage 1 落定（结果：不退回 `std::process`） | **能在较早 Stage 用一次编译验掉的不确定性，不得留到实现 Stage 再验**（与 PD-33 同源：把可判定项放到最近的可判定时点） |
| **PD-35** | **Stage 1 写 collector 互斥断言时按叙述句字面把 `collector-core` 放进了互斥集，测试当场判红**——同一份计划的 §Stage 1 依赖表明确写着每个适配器都允许 `collector-core`，即叙述句与表格本就不一致，而我是先写断言、后跑测试才发现 | 本文件 §5 **D-115** + Stage 1 的 `cargo test -p jpa-application --test architecture_guard` 首轮失败输出 | 架构守护类断言的**期望值来源必须是依赖表本身**而不是叙述句；写完立即跑单目标测试（不攒到全量门禁轮），使这类自相矛盾在第一轮就暴露 |
| **PD-36** | **Stage 1 按计划点名的三处同步完 pinned assert 后，全量测试仍出现一处失败**——第四处 `table_count == 60` 藏在 `crates/storage/tests/migration.rs`（集成测试目录），而计划 §Stage 1 只写了 `migration.rs:895/896` / `consistency.rs` / `repository.rs` 三个文件名 | 本文件 §5 **D-117** + `.scratch/p7s1-test.log` 的 `left: 64 / right: 60` 首轮失败输出 | 改「数量常量」类事实时，**不得按计划列举的文件名逐个改**，必须先跑一遍 `grep -rn "<旧值>" crates/*/src crates/*/tests` 拿到全集再改；且改完立刻跑**全量**而不是只跑定向单测（定向只跑了 `--lib`，漏了 `tests/`） |
| **PD-37** | **计划 §9.10 写「禁止 `--no-verify`」，但本仓根本没有提交钩子可绕**：`.git/hooks/` 下只有 `.sample` 文件、`git config core.hooksPath` 未设置（rc=1）、`scripts/` 下只有 `baseline.sh`/`quality-gate.sh`/`verify-increment.sh`，`docs/` 与 `scripts/` 全文 grep `pre-commit` 零命中 | 本轮三项实测均空 | 不得把「钩子会拦」当安全网：**提交环节当前无自动门禁**，唯一拦网是显式跑 `scripts/quality-gate.sh`。每 Stage commit 前实跑该 Stage 的定向测试并在 commit message 里写明跑了哪条；如需真拦截应建档 `scripts/pre-commit` 并回写 `JPA-07-009` 的安装步骤（本轮**不做**，避免在 P7 中途改开发环境） |
| **PD-38** | **Stage 2 写 domain 本体时只交付了 `ALL` 与 serde 属性，计划 §Stage 1 第 6 条同句要求的 `SPEC_TAGS` 一个都没建**（`grep SPEC_TAGS crates/domain/src/{metric,diagnostic,capability}.rs` → rc=1），直到动手写契约测试才暴露 | 本轮实测 grep 结果 + 事后补 17 个 `SPEC_TAGS`（`metric.rs` 11 + `diagnostic.rs` 4 + `capability.rs` 2，含为 `MetricUnitDimension`/`ScalarColumnSlot` 新建两个 impl 块） | 契约常量缺席**不会导致编译失败、只会让守护空转**，不能拿「编译通过」当完成信号：同一计划条目下的「本体 + 守护件」必须**同批交付**，写完本体立刻跑该条要求的那类测试 |
| **PD-39** | **本轮写契约测试有三处「先写断言、后读实现」**：① 误以为 `assert_contract` 返回 JSON 串（实际返回 `()`）；② 把 POC-02/POC-13 关系写成 `POC02 ⊆ POC13`（`HostCpuCapacity` 是离线臂，被 `requires_live_target()` 正确排除）；③ 以为 `Timestamp::from_raw(i64::MIN, Nanosecond, ..)` 不可归一化（`normalize` 走 `checked_mul`，×1 不溢出 ⇒ 实际返 `Some(true)`） | ①③ 写完自查函数体发现并当场改掉；② 实跑判红后按谓词分支重写（**未改 domain 代码——是断言错而不是实现错**） | 对**测试辅助函数与被测谓词**必须先在当轮读函数体/判据方向再写断言；写「不可满足/不可达」类断言时同时写一条**反向用例**（如 `edge_preservation_is_unsatisfiable_and_why` 与 `is_time_ordered` 的 `Some(false)` 分支），使方向写反时当场暴露而不是静默通过 |
| **PD-40** | **Stage 3 的跨线程反证用例有两处「先写断言、后读语义」**：① 给每个线程换不同 PID 却断言「同键重放只启动一次」——`RequestFingerprint` 含 pid，换 PID 按设计正是碰撞，测试把自己的设计当成了 bug；② 把 `thread_bridge_counters()` 写成线程闭包的尾表达式，量到的是未回收的中间态（尾表达式先于局部变量析构求值） | `crates/collector-core/tests/counters.rs` 的 `the_ledger_is_the_shared_side_and_counts_collisions_across_threads`（8 线程同一指纹 → 恰好一次 New + 7 次 deferred，另加一段「同键换 PID → Conflict 且 conflicts=1」）、`bridge_counters_are_thread_local`（显式 `drop(held)` 后再读） | 写跨线程/幂等用例前先读**指纹的构成字段**与 **Rust 的析构顺序**；线程体内不得 `unreachable!()`/`panic!`——线程 panic 会把 `Mutex` 打污，后续断言只能报 `PoisonError` 而不是真正错的那件事，故改用原子计数 + 事后断言 |
| **PD-41** | **新 fuzz 目标首版凭记忆写 API，一次编译报出四处错**：`encode_line`/`decode_line` 两个错型不能 `?` 串联、`BridgeResponse` 根本没有 `options` 字段、`error_response` 只有 3 参不是 5 参、`protocol::request` 是 3 参不是 6 参——与 **PD-39** 同族（第二次发生） | `fuzz/fuzz_targets/parse_bridge_frame.rs` 的模块级 `macro_rules! roundtrip` + 三处签名回读修正 | 新增 fuzz 目标 / 集成测试后必须先跑 `cargo +nightly check --offline --all-targets`（在 `fuzz/` 目录）再谈提交；`--all-targets` 覆盖 `fuzz_targets/`，这是本仓唯一能把 fuzz 目标纳入编译门的命令，P3~P6 六个目标都没跑过它（此前只有基线轮的 `cargo fuzz build` 会编） |
| **PD-42** | **手工 fuzz 烟雾跑污染了入库语料**：`cargo fuzz run parse_bridge_frame` 省略位置参数时，cargo-fuzz 把探索语料直接回填进 `fuzz/corpus/parse_bridge_frame/`——`git add -A` 前该目录膨胀到 **3541 个文件**（应为 26 条种子），差点把 3515 个探索种子提交进仓库。更糟的是 `fuzz/corpus/README.txt` 自带的「跑法」示例本来就是省略位置参数的形式，即文档在教人踩这个坑；而 `scripts/quality-gate.sh` 的 `run_fuzz_smoke()` 用的是带会话目录的形式，所以**门禁不会污染、手工跑会污染**——只有手工跑才暴露 | 已修：README 的跑法补成 `cp -R` 到 `fuzz/sessions/<ts>/` 再 `cargo fuzz run <target> "$session/<target>"`，并写明「万一污染了重跑 `bash fuzz/seed-corpus.sh` 即回到确定性状态」；本仓已重跑该脚本，六个既有目标目录逐字节不变（`git status --porcelain fuzz/corpus` 只剩 README.txt 修改 + 新目标 26 条新增） | **commit 前必查** `git status --porcelain fuzz/corpus` 并逐目录点数入库种子（此处不写竖线管到 `wc` 的命令，否则会撑破表格列）：入库种子数是确定值，出现 sha 命名文件即为污染。同理任何「手工跑的验证命令」都要与门禁脚本的调用形式逐字对齐，否则验证的是另一条路径 |
| **PD-43** | **按需面首版是「两头有实现、中间没接」的断头路**：`operation::READ_THREAD_INFO` 只被线形交叉核对用例引用，`bridge.rs` 有请求方法、`metrics.rs` 有状态计数与每线程 CPU 算法，`adapter.rs` 从不叫它们——**全绿用例一条都不缺，链子却是断的**（单测直接喂 json 帧调用算法，绕过了唯一能证明接线的入口） | 缺陷 12 / 12b / 12c（`POC-13 §10.4` 三行表）；补 `adapter.rs::collect_thread_detail` + 用例 `the_opted_in_catalog_pushes_per_thread_points_through_the_adapter`、`the_thread_detail_request_follows_the_threading_group` | 新增任何采集能力面，同批必须写一条**从 `Collector` trait 入口（`preflight`/`start`/`poll`）进**的用例，断言的是 poll 产物里的点数与属性，不是喂给算法的输入；「算法有单测 + 请求有常量」不构成能力已交付 |
| **PD-44** | **报告的分布段是手写的，与逐行表不符**：`POC-13 §8.2` 首版写「PARTIALLY_SUPPORTED 3 项 / UNKNOWN 0 项」，逐行统计实为 PARTIALLY_SUPPORTED 1、NOT_DETECTED 2、OBSERVED 9、VERIFIED 2、INFERRED 1、UNAVAILABLE 1、`—` 2（且两列口径不同，不能共用一个计数） | 本轮用脚本逐行 parse `§8.2` 表格第 3/4 列得出的计数 + 报告重写段（含「分布段必须由表算出来而不是手写」一句） | 表格与其汇总段是**同一事实的两个副本**（与 **PD-31** 同族）：写分布段的方式是「先跑脚本数、再把数字和口径一起写进正文」；两列口径不同的表必须分列计数并写明各自取的是哪一列 |
| **PD-45** | **把跨轮不变式写成了首次 poll 断言，三条用例当场全红**（`assert_eq!(calls, 1)` left: 0）：根因是没读预算常量就下断言——`DEFAULT_PARALLELISM = 4` 而 `SamplingGroup::ALL` 有 10 组，`MBeanKey::Threading` 排在第 6 个，首轮按设计**不含**该组，starved-first 让它在第 2 轮才放行 | `adapter.rs` 的 `drain()`（循环 poll 到 `Pending`）+ `the_thread_detail_request_follows_the_threading_group` 改断言「详情请求数 == Threading 到期轮数」，并在注释里写明「首轮没有 Threading 是正常形状」 | 涉及调度/背压/公平序的断言，**先读预算常量与分组顺序**（`budget.rs::DEFAULT_PARALLELISM`、`SamplingGroup::ALL`）再写；性质是「跨轮相等」就必须在多轮产物上断言，单轮断言只在容量足够时才成立，而那正是被测试改掉的前提 |
| **PD-46** | **偏差编号被引用先于登记，且出现撞车**：代码与报告里已写 `D-133~D-139`，入口文档 §5 只登到 **D-132**；更糟的是 `adapter.rs:29` 用 D-136 指「`Runtime#StartTime` 直读属 P8」、`POC-13:87` 用 D-136 指「javac `-encoding UTF-8`」——同一编号两个含义 | 本轮把 D-133~D-148 一次性落入 §5（16 行）；撞车裁定：D-136 = javac（报告与脚本已引用 3 处，改动面小的一方胜出），`StartTime` 让位 **D-140**，`adapter.rs` 引用改指 | 「登记」与「引用」必须同一轮完成：写入编号前先跑 §9 的编号池防撞三行 grep（含**本仓新件**，不只 docs），落盘后再 grep 一遍该编号的全部出现处确认语义一致 |
| **PD-47** | **增量脚本的 poc-fmt 日志漏脱敏**：`scripts/verify-increment.sh` 对 `CLIPPY_LOG` / `TEST_LOG` / `POC_CLIPPY_LOG` / `POC_TEST_LOG` / 汇总件五个产物都调了 `redact()`，唯独 `POC_FMT_LOG` 没有——而 `cargo fmt` 会把 `warning: \`/Users/<user>/.cargo/config\` is deprecated in favor of \`config.toml\`` 原文写进日志。后果是 **P6R6 起每一轮的 `*-poc-fmt.log` 都带个人主目录路径**（已逐件实测：P6R6 / P6R7 / P7R0 / P7R1 / P7R2 / P7R3 各 1 行，本轮 P7R4 首跑同样命中） | 脚本补 `redact "$POC_FMT_LOG"`（Stage 4 内修，不改判定口径）；本轮 P7R4 **用修后的脚本重跑**以保证证据由最终脚本产出。历史 6 件**不改写**（同 D-46 的处理：P3 的 6 份 `POST-DOCS-VERIFY-P3*.txt` 也未回溯改写，改写会让已归档件的哈希与当时结论对不上） | 与 D-46 同一类，但暴露面不同：**D-46 是「汇总件漏脱敏」，PD-47 是「六个产物里恰好漏了一个」**。教训是脱敏不能按「我记得哪几个要脱」写，要按「脚本产出的每一个文件」写——建议后续把 `redact` 收成「所有 `$OUT_DIR` 写入出口统一过一遍」的单点。**不得**在本 Stage 顺手扩 `scan_archive` 的扫描面到 `POST-DOCS-VERIFY-*.log`：那 19 件历史日志里仍有 `/Users/`，一扩就把下一轮权威门禁直接判红（扩面必须先清历史件，属 Stage 9 收尾的口径） |
| **PD-48** | **本轮新增的在线证据带真实主机名与个人主目录路径，而门禁 `15-redact-scan` 扫不到它们**：`scan_archive` 的扫描面是 `$RUN_DIR/*.log` + summary + `poc/reports/data/POC-*-console.txt` + `POST-DOCS-VERIFY-*.txt`——`poc/reports/data/` 下其余文件名（`POC-13-live-smoke*.txt`、`POC-14-*-arm-run*.txt`）**不在面内**，于是「redact-scan PASS」根本证明不了这些件是干净的 | 本 Stage 先按门禁 `redact_file` 的同一口径把 7 件里的 `/Users/<user>` 换成字面 `$HOME`（只动路径，不动任何实测数值）；主机名 `<user>deMacBook-Air.local` 与真实 PID **保留**——POC-01/02/03/10 的既有入库件同样是这个形状，本轮不单方面改口径 | ① **扫描面按文件名模式圈定就等于「换个文件名即可绕过自检」**：Stage 9 收口时要么把 `poc/reports/data/` 整目录纳入扫描面（须先清历史件），要么在 `measure-*.sh` / `smoke.sh` 的写盘出口统一脱敏。② 主机名与 PID 是**在线采集的固有内容**（`SELF pid=… name=…@host`），删掉就失去证据价值；正确做法是**只脱敏路径、保留标识**，并把「哪些字段算敏感」写进规范，而不是留给每个脚本作者临场判断 |
| **PD-49** | **偏差编号被引用先于登记同族问题第二次发生**（PD-46 的直接复现）：Stage 5 写代码时已在 `identity.rs`/`capabilities.rs`/`attach.rs`/`thread_dump.rs`/`smoke.sh` 里落了 **D-149~D-157**，而入口文档 §5 仍只到 **D-148**；本轮真机又新增 D-158~D-162 五条待登 | `grep -rho 'D-1[0-9][0-9]' docs crates poc \| sort -u \| tail` 与 `grep -oE '\*\*D-[0-9]+\*\*' 本文件` 的差集（修前：149~157 共 9 条只引未登） | 上一轮的防再犯措施（「写编号前先跑防撞 grep」）**只约束了写文档的一侧，没约束写代码的一侧**，故它失效不是偶发而是机制缺失。本轮改为可执行约束：① 代码里写 `D-1xx` 时同轮必须在 §5 建占位行（先写编号 + 「本轮补全」，出口前逐行填实）；② Stage 出口复算块（§9）固定带一行集合差，非空即不得 commit；③ 该条落进 `JPA-07-009` 的 Stage 出口清单建议（规范回写一条） |
| **PD-50** | **取证脚本报 PASS 但关键数据丢了两行**：`smoke.sh` 用行首锚 `grep -E '^F 臂：\|^真机虚拟线程可见性：'` 从 `--nocapture` 输出里抽 F 臂数据，而 cargo 会先把 `test <名> ... ` 写到**同一行**——三行里只捞到了一行（它正好落在新行上），F 臂开销与自污染两行全丢，而脚本依旧判 PASS | 抽行改 `grep -oE 'F 臂：.*\|真机虚拟线程可见性：.*\|自持锁注入：.*'`；两臂数据档现各三行（jdk21 均值 91 ms / jdk8 均值 242 ms） | 凡是「从测试输出抽数据」的步骤，必须**同时断言行数**（本例应为 3），否则管道上游少一行不会有人发现；且 `--nocapture` 下的 `eprintln!` 不保证行首对齐，行首锚本身就是一种错法 |
| **PD-51** | **手工验证路径写出的产物被 `git add` 捎带进 index**：为了快验两臂编译，手工跑了 `javac -d crates/collector-attach/java/classes`（而 `smoke.sh` 一律写 `target/attach-bridge/`），11 个 `.class` 因此进入暂存区，与 **PD-42**（手工 fuzz 烟雾跑污染 `fuzz/corpus/`）同族 | `git rm -r --cached crates/collector-attach/java/classes` + 删目录 + `.gitignore` 新增 `crates/**/java/classes/`（带理由注释）；`git status --porcelain \| grep -c class` = 0 | 手工验证命令必须与门禁/冒烟脚本的调用形式**逐字对齐**（包括输出目录）；每次 `git add` 前必查三件：`git status --porcelain fuzz/corpus`、`git ls-files \| grep -c '\.class$'` 预期值、以及暂存区里有没有 `target/` 以外的编译产出 |
| **PD-52** | **自己写的注释/断言被同轮实测推翻，而且一次推翻三条**：① poc `attach.rs` 写「`jcmd` 对 DisableAttachMechanism 报 `Unable to open socket file…`，与目标已退出同一句」——实测两代禁用都报 `The VM does not support the attach mechanism`；② poc `discovery.rs` 写「`jps` 会出现在 ps 快照里而不自己的输出里」——实测方向恰好相反；③ POC-13 报告 §8.1 写「JVM Capability Detection = PARTIALLY_SUPPORTED」而 §17.2 给 SUPPORTED，两处未对账。三者都是**沿用了未验证的规范文本或直觉方向**，不是笔误 | 本轮不再改注释了事，而是**把实测固化为可机读数据**：新增 `denial_matrix()` 四格真值对摊 + `looks_like()` 文本归因猜想，并补用例 `text_only_attribution_gets_the_measured_cells_wrong`（断言的是「21 臂读对 1/4」这个**失败事实**，而不是我原先猜的形状） | 三条约束：① 写进注释/断言的每一句归因必须能指回同一条命令输出；② 做不到就写成「待测」而不是写成结论；③ 同一能力在两个臂面出现两个标签时，必须在两处都写明对账关系（POC-13 §17.2 尾注） |
| **PD-53** | **交互 shell 的静默差异会直接产出假结论**：本轮连碎四次——① zsh **不对未加引号的变量做分词**，`CP="-cp $TJ"; javac $CP` 在 zsh 下把整串当**一个**参数，JDK 8 报「无效的标记」（看起来像 `tools.jar` 没找到）；② zsh 下 `--include=*.rs` 无匹配会中断整条命令；③ JDK 8 工具的中文输出在 `LC_ALL=C` 下被打成 `?????:`，真正的原因（`-d` 目录不存在）看不出来；④ 手工实验因类目录不存在得到「找不到或无法加载主类」，差点当成 JVM 行为结论 | 本轮 JDK 8 臂的真实原因是 **JDK 8 的 `javac` 对 `-d` 指向不存在的目录直接退出**（JDK 9+ 自建），`smoke.sh` 早就有 `mkdir -p` 而新脚本漏了 | 验证与复跑命令一律包在 `bash -c` / 脚本里，**不拿 `Bash` 工具的默认 shell 当口径**；错误信息不可读时先换 `LANG`/重跑原始命令拿到原文再下结论；假绿的排除靠对照「同一命令在已知正确环境下应该看到什么」 |
| **PD-54** | **`bash -n` 报的未闭合引号落在文件末尾**，行号完全不指向真实位置（本轮 `run-arms.sh` 第 25 行少一个收尾 `"`，报错写 `line 157: unexpected EOF while looking for matching '"'`）。更糟的是第一轮把它归因成了「bash 3.2.57 不支持这种嵌套写法」并把这个假因写进了注释——实测最小用例证明 bash 3.2 完全能解析该形状 | 定位手法：`head -n N \| bash -n` 二分收敛到具体行；并与仓内已通过校验的同形行（`crates/collector-attach/java/smoke.sh:30`）逐字比对 | **注释里不得写未经复现的原因**：只描述现象（少一个引号 + 报错落在 EOF + 二分定位），假因已当轮删除 |
| **PD-55** | **PD-48 同一族的第三次发生，且这次真的漏了入库**：本轮新增的证据件 `POC-13-threaddump-{jdk21,jdk8}.txt`（2/1 行）与 `POC-13-attach-{jdk21,jdk8}.json`（各 1 行）仍带 `/Users/<user>/…` 绝对路径。`smoke.sh` 里每一步都写了 `redact`，但两个件是**手工跑 `live_smoke --json` / 手工跑 cargo test** 产出的，根本没进脚本管道；而门禁 `15-redact-scan` 的扫描面只认 `POC-*-console.txt`，所以「redact-scan PASS」一直接着骗人。上一轮留下的两条措施（「写盘出口逐件调 redact」）**只约束了脚本自己写的文件**，而取证几乎总是手工补跑 | 复算：`grep -rl "/Users/" poc/reports/data/POC-1[34]-*` 期望无输出 | 三道同时上：① `crates/collector-attach/java/smoke.sh` 新增 `verify_redacted()` 收尾普查——**无条件扫整个 `${DATA}` 目标件集**而不是只洗自己那步的产物，洗不掉就 `rc=1`（手工跑出的件也会被洗）；② `scripts/quality-gate.sh::scan_archive` 的扫描面纳入 `poc/reports/data/POC-1[34]-*`，把「换个文件名即可绕过自检」这个口封住（历史件 POC-01/02/03/10/R28-* 按 PD-48 裁定不动，故只收 P7 两族）；③ 存量四件按 `redact_file` 同口径洗掉（只动路径，**不动任何实测值与 PID/主机名标识**） |
| **PD-56** | **PD-52 同族第二次发生，且两处都在「自己新写的断言的期望值」上**：① `capability.rs` 用例写「`UNAVAILABLE + DisabledByTarget` → `UNSUPPORTED`」，实测投影是 `NOT_DETECTED`——被引用的 `SupportGrade::GRADE_TABLE` **就住在同一个文件的第 205 行**，我没查表而是凭「目标关了就等于不支持」的语义直觉；② `entity_store.rs` 用例按 `rows[0..2]` 位置下标取夹具行，而 `rows()` 的顺序是 `CapabilityKind::ALL` 的**声明序**（`JfrStream` 排在 `ContainerAwareness` 之前），于是「容器臂落 EXTERNAL_COMMAND」这条断言实际查的是 JFR 行——**如果两行的期望列恰好同形，它会静默通过**（假绿，而不是判红） | 两条用例的首轮判红输出：`capability.rs:1107` `assertion left == right failed, left: NotDetected, right: Unsupported`（`GRADE_TABLE` 第 205 行同文件可查）+ `entity_store.rs:2473` `left: Text("JFR_STREAM"), right: Text("CONTAINER_AWARENESS")` | ① 的修法不是改期望数字了事：补注释写明「DisabledByTarget 投影 NOT_DETECTED 而非 UNSUPPORTED，否则会把『目标禁用』读成『平台结构性不提供』并给出改 JVM 参数的错建议」，把直觉与表的差异说清；② 的修法是新增 `capability_row(rows, kind)` helper 按语义键定位并在文档注释里写明「将来调表序会静默换掉被检查的那一行」。两条约束：**凡断言投影结果，期望值必须从同文件的表或其行列注释得出**（不得凭语义直觉）；**凡定位夹具集合一律按语义键，只有当顺序本身是被测对象时才用下标**（此时必须同时断言长度与该位置的身份） |
| **PD-57** | **上一轮登记的 PD 行本身列数不对**：§6 表头是「编号 \| 现象 \| 证据件 \| 防再犯措施」四列，而 **PD-52~PD-55** 四行只写了三列（把证据与措施合进同一格）——渲染后末列空白，「证据件」这一维在四行上系统性缺失。这与 **PD-31**（同一事实维护多个副本、改一处漏三处）同族，只是这次漏的是**结构**而不是取值 | 本轮列数普查修前输出：`PD-52`~`PD-55` 四行的结构竖线数为 **4**（其余 PD 行均为 5），即四行都少一列 | 四行逐行拆成四列（仅插入列分隔符与补回被吞掉的引导语，**不改任何事实与措辞**），并把列数校验收进 §9 的 Stage 5 出口复算块：`awk` 普查 `^\| \*\*PD-` 行的结构竖线数（排除 `\|` 转义）期望全为 5。约束：**新增表格行必须按表头列数当场校验**，不得只靠肉眼——Markdown 对少列的行不报错，它只是安静地把空位留出来 |
| **PD-58** | **结构普查工具一上就查出一处 P6 遗留的真缺陷**：`JPA-P1-工作包台账.csv` 第 71 行（WP-P6-012）的 Acceptance 字段里写着 `kernel::{Confidence, …}`，含**未加引号的 ASCII 逗号**，于是该行按 CSV 规则解析出 **15 列**而表头是 14 列 | 修前 `csv.reader` 普查输出 `列数异常 [(71, 15)]`；它自 P6 收尾起就在仓库里（修前 `git show HEAD:…` 同样命中），此前每一轮「台账已同步」的断言都只是**肉眼看行**，从未跑过解析器 | 只做引用、不改文字：该字段整体加双引号。工具化：**台账列数普查收进 §9**（`csv.reader` 逐行断言 14 列），并与 PD-57 的表格列数普查同批执行——凡是人工维护的结构化档（CSV / 表格式登记）都不得只靠肉眼验收 |
| **PD-59** | **Stage 6 段 4 首次编译时 5 条用例同红，根因是自己新写的两个期望值**：① `HprofVersion::from_head()` 对**整段 32 字节**做 `from_utf8` —— 而 HPROF 头在版本串 NUL 之后紧跟 4 字节 identifier size 与 8 字节时间戳（必然出现非 UTF-8 字节），于是**任何真产物恒判失败**，两臂的 `1.0.2`/`1.0.1` 都读不出来；② 用例里的 hex 常量是手抄的，抄错一位 | 修前 `cargo test -p jpa-collector-jfr --lib` 5 条同红输出（`left: None / right: Some(V1_0_2)` 一族）；修后 167 passed 全绿 | 两条纪律并入 `JPA-07-009`：① **变长/带终止符的字节头解析必须先按边界截断再解码**，不得对全缓冲 `from_utf8`（本轮同时把「head16 判不出代际」固化为反证用例，使「为省字节数改回 16」当场红）；② 从证据件抄进测试的 hex/串常量**必须由脚本从证据生成而非手写**，抄完立刻 `grep -F` 回证据文件核字面 |
| **PD-60** | **`jfr-arms.sh` 的收尸段首版用 `sleep 1` 后一次性判定目标是否退出**，而本轮目标是 `-Xmx128m` 的合成负载 + Rosetta 臂，1 s 内常未退净 ⇒ 脚本按「收尸失败」`return 1`，**且这个 `return 1` 在 `redact_files()` 之前**（D-180 同源的第二处）：五份带 `/Users/…` 的原件差点直接进仓 | 首版实跑的 `return 1` 分支 + 修后 run3 两臂四臂 rc=0 全档；`git ls-files poc \| grep -cE '\.(hprof\|jfr)$'` = 0 | ① 收尸改**轮询到上限**而不是定点 sleep；② **任何 `return 1`/`exit` 之前必须先跑脱敏**（本轮把 `redact_files()` 提到所有出口路径之前），因为「测量失败」与「泄漏」会叠加成最坏形状；③ 测量件脚本一律 `bash -n` + 真机跑一次才算交付，不得只写不跑 |
| **PD-61** | **PD-46/PD-52 同族第三次：偏差编号撞车**。本轮 POC-14 报告初稿把 gzip 事实写成 D-175、把流程澄清写成 D-184，而 `git grep` 显示代码注释已先占用 **D-168/D-169/D-171/D-172/D-173/D-180**（`heap_dump.rs:41`、`lib.rs:12/31`、`policy_templates.rs:13/33/217`、`recording.rs:874/1354/2088/2813`、`jfr-arms.sh:107/138/300`）——**登记前先用了号** | `git grep -nE 'D-1(6[89]\|7[0-9]\|8[0-7])' -- crates poc` 的命中表（本轮实测）；修后报告/代码/入口文档三处编号一致 | 硬流程：**新编号必须先在入口文档占号再在任何文件引用**。具体做法是登记前跑一次 `git grep -ohE '\bD-1[0-9]{2}\b' \| sort -u` 拿到已占集合，从集合上界 +1 起编；本轮把它加进 §9 复算块的「只引未登集合差必须为空」检查，使「引用了未登记的编号」成为可机械检出项 |
| **PD-62** | **可复算块硬编码本机绝对路径**：§9 第一行写死 `cd /Users/<用户>/Documents/JPA`，从 Stage 0 起一路 commit 到本轮（HEAD 版本仍如此）。后果有两层：① 换机/换用户/CI 上整块直接跑不起来，「可复算」名不副实；② 本机用户名进了一次交付文档，与 `JPA-07-009 §7.3`（敏感数据）和 PoC 证据件的脱敏纪律（PD-55 / D-165）不一致——那条纪律此前只约束 `poc/reports/data/`，没约束 `docs/` | `git show HEAD:本文件 \| grep -c "$HOME"` = 1（本轮改前实测）+ `grep -rln "$HOME" docs/reports/JPA-P7-*.md` | 改成 `cd "$(git rev-parse --show-toplevel)"`，并在 §9 末尾加一条**取反断言**：`if grep -rn "$HOME" <三件入库文档>; then exit 1; fi`（针用 `$HOME` 而不是字面 `/Users/`，否则会被本块自己的脱敏检查行自撞）。纪律面补一句到交付清单：**脱敏范围是「一切入库件」，不只 PoC 证据件**（`JPA-P7-首轮交付物清单.md` 是 Stage 9 件，本轮只登记口径、不代写那份文件） |
| **PD-63** | **出口声称与表盘不符**：Stage 6 出口写的是「偏差已登记到 D-202」，而 `grep -n '^\| \*\*D-' 本文件` 实测表盘只到 **D-188**——D-189~D-211 共 23 条只存在于 `crates/*` 与 `poc/*` 的代码注释里，**docs/ 全仓零命中**。后果：追溯矩与门禁轮拿文档当唯一事实源时会认为这 23 条不存在，而计划 §Stage 7 出口条件恰恰要「本轮全部偏差已登记」 | 本轮把 D-189~D-220 逐条从代码注释挖回定义并补登 §5（表尾留一条 HTML 注释说明该缺口来源）。硬流程升级：**「登记」的判定单位从「写过」改为「文档表盘命中」**——§9 复算块加一条 `comm -23 <代码引用号> <文档登记号>` 必须为空的机械断言，PD-61 的「先占号再引用」只防撞号、不防漏写 | §9 Stage 7 复算块的「只引未登集合差为空」断言（与 PD-61 共用机制，但从「集合为空」细化为「两侧表盘对比」）+ 本行 + `docs/reports/evidence/POST-DOCS-VERIFY-P7R7.txt` |
| **PD-64** | **崩溃现场件含本机路径与环境变量，不得入库也不得全丢弃**：D-211 的 `hs_err_pid*.log` 四份带 `/Users/…`、完整环境变量表与真实 pid，而取证价值全在里面的三帧与寄存器表 | 采「**正文抄录 + 原件阅后即焚**」：崩帧、`si_addr`、关键寄存器、objdump 定位结果逐字抄进 D-211 行（无需原件也可复核），仓库根四份 `hs_err_pid*.log` 当场删除。**不得反向处理**（只归档而不抄录 = 泄密；只抄录而声称现场已删 = 假账，所以两件事必须同轮做） | 本文件 §5 D-211 行（含三帧与 `si_addr=0x000000030cdb9034`）+ 本轮 `ls hs_err_pid*.log` 零命中 + §9 的计数断言 |
| **PD-65** | **判据换形而无对照入档 = 迁就结果**：`samples_not_wildly_scattered`（`max ≤ 2×min`）在 JDK21 命中臂被一次机噪判红（`[92.6, 79.6, 70.9, 69.9, 70.8, 88.9, 120.1] ms`，max/min=1.72）后本轮把它换成 `median_supported_by_majority`——若只写新判据，读者无法判断这是「测得更准」还是「改到能过」 | 换形时**三件事必须同时入档**：① 被判红的原始序列逐字写出；② 新判据测的是不同性质（本例从「最值比」换到「多数样本是否支撑中位数」，即防双峰而不是防跑飞）；③ 旧判据的红是真实发生过的事件（写在 D-215 而不是仅写在注释里）。§9 复算块对新旧两个名字各 `grep -c` 一次：**新名必须在位、旧名必须为零**，否则就是只改代码不改文档 | 本文件 §5 D-215 行（含原始序列）+ §9 Stage 7 复算块的两条名字断言 + `poc/poc-14-diag-safety/src/arms.rs` |
| **PD-66** | **门禁的一个检查项对新增证据族整族失明**：`scan_archive` 用 `[[ -f "$f" ]] \|\| continue` 过滤，而 D-222 把 E 臂证据做成了**目录**——于是 `poc/reports/data/POC-14-*` 的 glob 解到目录名就跳过，「扫描 N 个文件全干净」实际没看那 127 件一眼（而它正是本轮真发生泄漏的一族） | 扫描面展开目录（`find -type f ! -name '*.class'`）；实测本轮展开后共 **392** 件（含历史件）。防再犯：扫描件数必须**打进 summary 可见**（不只看 PASS/FAIL），因为「文件数为 0」与「全干净」在只看结果时不可区分 | `scripts/quality-gate.sh` 的 `scan_archive`（本轮改）+ 本轮 harness 实跑输出「扫描 392 个、泄漏 20 个（均为 PD-47/PD-48 已裁的历史件）」与「两个 E 臂目录 0 命中」 |
| **PD-67** | 本机 `/bin/bash` 是 **3.2.57**（macOS 自带），`set -u` 下展开**空数组** `"${arr[@]}"` 直接 `unbound variable` 退出（本轮实测 rc=127）——门禁脚本大量用数组，新增展开写法时若不护这个坑，`15-redact-scan` 会从「报告泄漏」变成「莫名 FAIL」 | 统一写 `${arr[@]+"${arr[@]}"}`；并在注释里写明这不是洁癖而是本机实测。防再犯：**门禁侧新写的 bash 必须过 `bash -n` + 真跑一次**（PD-60 同纪律），因为 `bash -n` 能过而运行为 abort 的正是这类 | `scripts/quality-gate.sh` 的 `scan_archive` 展开段注释 + 本轮 `/tmp` 最小复现实测（rc=127 vs rc=0） |
| **PD-68** | **对账脚本自身留号段盲区，且非空判定寄生在 git 状态上**：为 PD-63 写的 §9 PY8 首版用 `D-1[0-9][0-9]` 取引用面，该模式**只覆盖 D-100~D-199**，而 P7 编号池已推到 D-222 ⇒ 「只引未登集合为空」这条专门用来防漏登记的断言，恰好对 Stage 7 新落的 D-200~D-222 整段失明（改成号段无关后引用面从 **74** 涨到 **91**）。同一段里还有两处一次性写法：`len(untracked) > len(tracked)` 以「本轮代码尚未 `git add`」为前提，Stage 7 staged 之后实跑 **rc=1** 判假；`len(ref_pd) >= 20` 是拍脑袋阈值（代码注释只引用流程类 PD，实测 **16**） | ① 正则换成号段无关的 `(?<![A-Za-z0-9])D-(\d{3})(?!\d)`——前置排除同时挡掉 `PD-` 误计；② 非空判定改成**与 git 状态无关**的两个量：扫描件数 ≥ 200（实测 366）+ 引用表盘推进 `max(ref_d) >= 221`，另加一条「ref_d 中 ≥ 200 的元素数 >= 15」直接钉住「新号段确实被看见」；③ 引用侧下限按实测留余量写 12；④ **纪律**：任何以「集合为空」判通过的断言必须配一个与实现状态无关的规模下界，否则它会在最需要它的那一轮变成假绿（与 PD-63「判定单位改为表盘命中」同族，本轮补的是「表盘自身的覆盖面」） | 本文件 §9 Stage 7 复算块的 PY8（修正后实跑 rc=0）+ 实测数字 74→91 / 366 件 / max 221 / 16 条 PD 引用 |
| **PD-69** | **列数普查只盖了一张表**：为 PD-62 写的 §9 PY7 只扫以 `PD-` 加粗号开头的行（硬编码「逐行 5 个列边界 = 4 列」），而 **D 表的 119 行一条未查**。本轮恰好是 D 表里 D-215（`s-med` 的绝对值写法，两侧各一个竖线）与 D-222（bash 逻辑或，连写两个竖线）各含一对**裸竖线** ⇒ GFM 表格语法下该行的列数被打断、「依据」列内容溢到「证据」列外——文本里登记仍在，**渲染后不可读**，而追溯矩阵与门禁轮拿的是渲染件。同族错同样中了 PD-63（grep 模式里带一个竖线）与 PD-66（bash 逻辑或），因为「代码段里的竖线在表格单元里必须转义或改写」这件事没进普查的判定项 | ① **两张表都普查且各自声明期望列数**（PD 表 5 个列边界 / 4 列，D 表 4 个 / 3 列），不把 D 表塞进同一个数字；② 顺手把「表盘完整性」钉死：PD 号段自 PD-31 起连续、D 号段 D-104~D-222 连续，缺号即表盘不完整；③ 裸竖线**优先改写而不只是转义**（绝对值写成 `abs(s-med)`、集合基数写成中文描述），因为反斜杠转义在代码段里可读性差、后续编辑容易丢掉；④ **纪律**：列式普查的覆盖面必须按「表」计而不是按「本轮新改的那张」计，否则它只保护记得住的那一半 | 本文件 §9 的 PY7（改后实跑 rc=0）+ 四处改写（D-215 / D-222 / PD-63 / PD-66）+ 本轮实测：PD 38 行号段连续、D 119 行号段连续 |
| **PD-70** | **DRIFT 归因的两侧口径不一致会自己造出幽灵新增**：§9 的 `added7` 按脚本原样（叶子名 **不去重**）数出 404 条，而拿它去对 crate 的用例清单时，`comm` 是按行位置对齐的 —— 同名用例跨 lib 与集成测试目标各出现一次时（本轮 `serde_round_trip_keeps_the_spec_tags` 即如此），第二份同名会被判成「不属于该 crate」，于是正确实现反而报出一条归因不掉的泄漏 | 归因判定**两侧统一去重**（`sort -u` 后 403 条，全部落在 diagnostics 的 413 条唯一叶子名内，泄漏 0），而「增删条数」仍按脚本原样口径报（404 / 0），两个口径各写各的、互不冒充；另注明 `jpa-agent-jvmti` 的用例数为 0 —— 它的验证在 C 侧与 build.rs 探测，不在 Rust 测试目标里 | 本轮实测：不去重 leak=1、去重 leak=0；`jpa-diagnostics` 414 条 / 唯一 413 条；`POST-DOCS-VERIFY-P7R7.txt` 的「叶子名差异行：404」+ 本文件 §9 Stage 7 复算块的 leak7 断言 |
| **PD-71** | **复算块里「期望 0」的计数判定在 `set -e` 下语义倒置**：`grep -c` 零命中时**退出码是 1**，于是「断言成立」反而让脚本中止——本轮整体重跑 §9 时先撞在 Stage 5 块的 「`unprobed_entry` 行里 `with_source` 的命中数（期望 0）」那条（rc=1 直接 abort，且没有任何红项文案），看起来像「复算失败」而实际是「复算通过」。同类裸计数写法在 Stage 1/3/4/5 块里共 **5 处**，它们在此前每轮的**局部**复跑里都没暴露（局部跑没带 `set -e`） | 五处一律改成三件一套：计数先取进变量并尾随短路兜底、再用显式 `test` 判非零即 `exit 1`、成立时 `echo OK` 留正向痕迹；顺带把 BSD grep 不认的 BRE 反斜杠竖线改成扩展正则。**纪律**：复算块必须**整块在 `set -e` 下跑一次**（局部段落跑过不等于整块跑过），批量改写这些行时又踩了 PD-60/PD-67 那条老纪律：改写后的块**必须先 `bash -n`**——本轮批量替换把五条 `echo` 的收尾引号吞掉，靠整块跑才暴露。**纪律**：整块复跑不是洁癖，它是唯一能同时抓住「语义倒置」和「语法残废」的动作；且任何「期望 0」的判定不得以裸计数命令结尾 | 本文件 §9 的 Stage 1/3/4/5 五处改写 + 本轮整块 `bash -e` 实跑 rc=0 |
| **PD-72** | **写了 5200 行实现而它们一行都没参与编译**：`collector-otel` 的六个新模块文件全部落盘后，`lib.rs` 仍停在 Stage 1 的 27 行纯 `//!` 文档，没有一句 `pub mod`。于是 `cargo clippy -p jpa-collector-otel --all-targets` **干净返 0**、`cargo test -p` 报 `0 passed`——两个信号都长得像「无事可做」。直到补上 `pub mod` 才一次性报出 **18 个编译错** | 新 crate 的模块实现不得只在 `lib.rs` 里写模块表：建档同轮就要把 `pub mod` 挂上去（宁可用空文件占位也不不得让实现游离在编译面之外）。**判定方法**：一个 Stage 结束时假设自己写了新模块，那 `cargo test -p <crate>` 的用例数必须从 0 变成非 0；仍是 0 就是没接上，而不是「测试还没写」 | 本轮补 `lib.rs:42-47` 六个 `pub mod` 后一次性暴露的 18 个编译错（含三个真缺陷：`QualityState` 不存在的两个变体名、`Timestamp::unix_millis` 签名、`TrySendError::into_inner` 不存在） |
| **PD-73** | **测试侧自造错误共 13 处，全部源于「凭记忆写常量/凭直觉写解析」**：`Instant::now().subsec_nanos()` 不存在；`url.rsplit(':').next()` 从 `http://127.0.0.1:58962/v1/traces` 拿到的是 `"58962/v1/traces"` 而不是端口，于是 `.expect("端口")` 连炸 7 处；`incoming.peer.port() == bound.bound_addr().port()` 这个断言**本身是错的**（peer 是客户端临时端口，两者相等才是 bug）；`head_complete_len` 期望 21 而实为 19（手数 CRLF）；`for outcome in [poll, stop]` 两元素类型不同；`remove_dir_all(…artifact_dir)` 移动借用 ×7 | 端口解析抽成 `endpoint_port(&collector)` 一个助手并替换全部 7 处；`peer` 断言改为 `is_loopback()` + `assert_ne!`（断「两端不同端口」而不是「等于监听端口」）；长度常量不手算而就地推导。**纪律**：测试里的每个数值常量要么由被测函数自己产生，要么在同行写出推导式；同一处解析逻辑出现在三个以上用例里就必须抽助手（不抽的话修一次要记七处） | 本轮测试轮次从 76/17 → 83/11 → 86/8 → 94/2 → 95/1 → **96/0** 的逐轮红项清单 |
| **PD-74** | **`#[must_use]` 加在返回 `Result` 的函数上是空断言**：`receiver::preflight(&self) -> Result<(), JpaError>` 带着无文案的 `#[must_use]`，clippy 的 `double_must_use` 直接判红——`Result` 本来就是 must-use，这个属性只是在制造「我以为我钉住了」的假感觉 | 删属性而不是加文案（加文案同样会被判，因为重复的是语义不是措辞）。同类：`assert_eq!(x.exists(), false, …)` 被 `bool_assert_comparison` 判红 → `assert!(!x.exists(), …)`；`Default::default()` 后逐字段赋值被 `field_reassign_with_default` 判红 → 改结构体字面量 + `..Default::default()`（`by_status: BTreeMap::from([...])` 一并进初始化器才能保持不可变 `stats`） | 本轮 clippy `-D warnings` 的六条红项清单与逐条改法 |
| **PD-75** | **把「调用发生了」当成断言**：`artifact.disclosures();` 裸调一行就算测过（`unused_must_use` 报的正是这件事）。一个返回 `Vec<String>` 的披露函数，不调用不会失败，调了不断内容也不会失败 | 改成断内容：`assert!(disclosures.iter().any(\|l\| l.starts_with("§4.4 协议记录")))` 与「schema 版本缺位必须披露」两行。**纪律**：`disclosures()`/`render()` 一类「把事实变成行」的函数，用例必须断**行里有什么**，而不是断它没 panic | `crates/collector-otel/src/artifact.rs` 的 `write_payload` 用例改写 |
| **PD-76** | **「留空即通过」型断言在跨 crate 对账里会默默失效**：`assert!(row.get("mode").unwrap_or_default().is_empty(), …)` 在列被**改名而彻底消失**时同样为真（`get` 返 `None` ⇒ `unwrap_or_default()` 得空串）。变异复验坐实：把 `RAW_ARTIFACT_COLUMNS` 里的 `mode` 改成 `mode_bits`，列序对账用例判红了，而这条 mode 语义用例仍 ok | 改成 `matches!(row.get("mode"), Some(""))`（区分「列在且为空」与「列不在」）。**纪律**：任何用 `unwrap_or_default()` 兜底的断言，落盘前先问一句「如果被查的东西根本不存，这条断言还成立吗」；成立的断言等于没断 | 本轮两次变异复验的原始输出（第一次：改列名 → 5 passed / 3 弱断言仍 ok；第二次：改码值 → 三条同时判红） |
| **PD-77** | **跨 crate 字面量对账本轮首次在本 crate 就摊到真缺陷**（PD-76 的变异复验之外）：`raw_artifact.mode` 的列名与十列都对了，却没对**列语义**——表面对账只能证明「列名一致」，不能证明「填进去的值能被对方解释」。真正把两侧接上的是一行注释外加一次 `grep` 到 storage 侧的 `READONLY_MODE: u32 = 0o444` | 对账用例必须同时钉**名字**与**取值口径**两类事实（本轮体现为 `the_mode_column_is_octal_permission_bits_not_a_source_label` 去读 storage 侧常量与 `mode_bits()` 签名）。**纪律扩展**：新 crate 只要产出「别的 crate 拥有的表/码/列」，建档同轮就要配一份 `tests/*_surface.rs`，不得留到 Stage 9 统一补 | `crates/collector-otel/tests/otlp_surface.rs` 八条用例 + **D-232** |
| **PD-78** | 计划 §Stage 8 第 4 条把 POC-13 的 CPU Profiler / JVMTI / ProcFs 三臂写成「在本 Stage **或** Stage 9 补齐」，是一个可向后顺延的分支——但「顺延」与「静默不做」的区别必须有人写下 | 本轮不当场假装补齐，而是把三条缺臂逐条写进 `poc/reports/POC-13-实验报告.md` 的 §限制，每条注明来源口径（**D-107/O6** 的当轮实测：async-profiler 不存在、perf 需 root、dtrace 受 SIP）与「未实测 ≠ 不支持 ≠ 已兼容」三不是措辞，并把它们挂进 Stage 9 的 POC-18 矩阵位 | POC-13 §限制 的三行缺臂 + §4.2 环境不可得清单 |
| **PD-79** | **PD-36 的防再犯措施本轮未执行**（同类事第二次发生在同一个 Phase）：Stage 8 把 `collector-core::contract::ArtifactKind` 从 5 值扩到 6 值，改完后只跑了 `cargo test -p jpa-collector-otel`——新 crate 105 条全绿，而 `crates/collector-core/src/lifecycle.rs` 里 `scope_tags_are_stable_and_never_claim_an_unmodelled_kind` 的 `assert_eq!(cases.len(), ArtifactKind::ALL.len())` 一直红到 **P7R8 权威增量轮**才被发现。PD-36 的结论逐字写着「改完立刻跑**全量**而不是只跑定向单测」，本轮恰恰只跑了定向 | `docs/reports/evidence/POST-DOCS-VERIFY-P7R8-test.log` 首轮（1 failed / `left: 5 right: 6` @ lifecycle.rs:1377）+ 本文件 §6 PD-36 原文 | 本轮新记的**硬闸**：改动任何被其它 crate 拥有的**枚举 / 常量 / 表结构**后，出口前必须跑被改 crate 自身（`cargo test -p <被改 crate>`），不得只跑新 crate；且 §9 Stage 8 复算块新增一条「`ArtifactKind::ALL.len()` 与 `scope_tag` 标签行数相等」的表盘断言，把该红项永久钉住 |
| **PD-80** | **两个脚本的 test 臂都没有 `--no-fail-fast`**：一个红项就中止整个 workspace 运行，于是 P7R8 首跑只有 **40 个测试目标 / 917 条**（同轮应约 138 / 3460），而汇总里的「用例名集合等价」比对拿的就是这份残缺日志——叶子名差异行 **4274** 全是截断噪声，既不能当 DRIFT 也不能当回归。原先每一轮都是全绿所以从未暴露；它把「一处红」放大成「其余全部未知」 | `docs/reports/evidence/POST-DOCS-VERIFY-P7R8.txt` 首跑的 `测试总量：917 passed / 40 个测试目标` 与 `全名差异行：4274` | 已同时给 `scripts/quality-gate.sh` 的 `04-test`/`08-poc-test` 与 `scripts/verify-increment.sh` 的两条 test 臂加 `--no-fail-fast`（保持 PD-29 的逐字同命令口径）；另加 §9 断言：读 DRIFT 数字前必须先校 `TARGETS` 与上一轮同量级（不等就是截断，结论无效） |
| **PD-81** | **手工验证跑出的临时件留在工作树里，`git add -A` 会把它措带进仓**：为了快验 `monitor sample --replay`，手工跑了一次 `jpa --data-dir .tmp-monitor monitor sample ...`，`ApplicationService::bootstrap` 因此建了完整的目录树（`archive/ artifacts/ audit.jsonl backups/ cache/ datasets/ indexes/ ...`）且**未被 `.gitignore` 覆盖**（`git check-ignore .tmp-monitor/` → 未忽略）。与 **PD-51**（手工 javac 产出进 index）、**PD-42**（手工 fuzz 烟雾跑污染 corpus）同族 | `git status --porcelain` 本轮实测 `?? .tmp-monitor/`；黑盒测试本身走 `tempfile::tempdir()` 自动回收，只有**手工补跑**会留残留 | `commit` 前只按**显式路径列表** `git add`（不用 `git add -A`/`git add .`）；本阶段的 `.tmp-monitor/` 不进入暂存区。同类手工验证一律用与测试 harness 相同的临时目录形式（`tempdir`），不自定义仓库内路径 |
| **PD-82** | **录制夹具首版写成了静态 `Uptime`，直到实跑才暴露与 §7.6 身份复核的冲突**（PD-39「先写构造、后读谓词」同族再现）：首次 `monitor sample --replay` 直接退 4「目标身份在采集中变化（期望…，观测…）」，一次点不落——因为静态 `Uptime` 与固定 `target_started_at_ms` 不满足 `now - uptime ≈ started_at` | 修前实跑输出 RC=4 + 修后 `monitor sample 99999 --replay` 产 11 点（dropped_points=4 为真背压）| 写回放/夹具前先读**消费端对该字段的校验谓词**（本例是 adapter 的身份推算公式），把「夹具必须自洽」当设计约束而不是事后发现；修法定为回放臂动态化（**D-250**），不改生产代码 |
| **PD-83** | **`report/diagnostics.rs` 首版写了两个不存在的断言/构造**（PD-39「先写构造、后读谓词」同族再现）：① 测试调了一个没定义的 `DiagnosticService::default_for_test()`；② JSON 信封断言 `conclusion.code == report.exit_code`——但 `ExitCode` 的 serde 实现把 `report.exit_code` 序列化为**标签字符串**（`"APPROVAL_REQUIRED"`），而 `conclusion.code` 是 **i32 数值**（两者不同型，实跑报 `left: Number(8) / right: String(...)`） | ① 改用公开的 `DiagnosticService::with_authorization(DenyAllAuthorization, MemoryApprovalStore, SecuredAuditLog(MemoryAuditSink), "tester")`，不为测试往生产 API 添面；② 断言改为 `report.exit_code` 是字符串、`conclusion.code != 0`、`conclusion.partial == true`。**先编译、再实跑、后定稿**：本轮靠真跑 `cargo test` 暴露，非纸面推断 | 写跨序列化边界的断言前先想清字段的**落盘类型**（枚举是进标签还是进数值），不拿内存形态 `==` 线上形态；不为测试便利往 service 添 `*_for_test` 构造器，用已有的注入口 |
| **PD-84** | **`run-matrix.sh` 首版的 `CHECK-BLOCKED` 分类器扫的是整个累计日志**（`grep -q "cc-rs" "$LOG"`），而 matrix.log 是多 target 顺序追加的：一旦前面的 target 出过 cc-rs，后面任何 target 的真实代码错都会被误标成 BLOCKED——**分类器的正确性就是结论的可信度上限** | 改为先记本轮块起始行 `start`，再用 `tail -n +"$start" "$LOG" \| grep -q` 只扫当前 target 区段。该修正**在实跑前**发现（非靠误分类的现场输出）；实跑得到 macOS 两臂 PASS / Windows BLOCKED / Linux UNVERIFIED 五条干净 RESULT | 写多轮追加日志的分类/断言时，判据必须锁定到**本轮区段**而非全量 grep；先把分类边界想清楚再落盘，不拿「结果看着对」当分类器正确的证据 |
| **PD-85** | **门禁 step 28 的 `--out` 用了相对仓库根的 `RUN_DIR`，被子进程 CWD 篡改落点**：`run_poc_14_step` 走 `cargo run --manifest-path poc/Cargo.toml`，cargo 把子进程 CWD 切到 `poc/`，于是 `--out "${RUN_DIR}/POC-14-E-arm-lite"`（`RUN_DIR` 是 `docs/reports/evidence/<STAMP>`）被解析成 `poc/docs/reports/evidence/<STAMP>/POC-14-E-arm-lite/`——E-arm-lite 副产物散到了仓库外的新树，且其 `classes-g/classes-nog/TraceTarget.class` 被一次宽口径 `git add` 捎带进 index（**D-222** 已声明 `.class` 不入库、`.gitignore:53` 注释「入库只会让一件二进制冒充证据」）。对照 step 30 `smoke.sh` 从根 CWD 跑，其 `SMOKE_DATA="${RUN_DIR}/live-smoke-data"` 正确落在主归档——**同一相对 `RUN_DIR`，跨 manifest 边界的臂才会中招** | 权威轮 `docs/reports/evidence/20261205T044450Z/28-poc-14.log` 尾行「报告：`$HOME`/Documents/JPA/**poc**/docs/reports/evidence/20261205T044450Z/POC-14-E-arm-lite/POC-14-E-arm.json」（poc 前缀即错位铁证）；`git status` 曾现 `A poc/docs/**/*.class` 与 `A .tmp-monitor/*` | ① step 28 的 `--out` 改绝对 `"$ROOT/${RUN_DIR}/POC-14-E-arm-lite"`（`ROOT` 已在 `:91` 定义为绝对仓库根）；② `.gitignore` 补 `poc/docs/` 与 `.tmp-monitor/`（后者 **PD-81** 已识别为未覆盖，本轮落盘）；③ 收尾 commit 只按显式路径 `git add` 并对 `.tmp-monitor/*`、`poc/docs/**` 执行 `git rm --cached` 剔除；④ 权威轮里的 poc/docs 是修复前产物，其 `28-poc-14.log` 仍是 E-arm-lite 实跑的合法见证（步判定与 `src_digest` 不受落点影响），故不为搬这一份副产物重跑整轮——与 P6 清单「件头停在旧哈希非证据丢失」同裁定 |

---

## 7. 技术风险（**R-66 起**，同步进 `JPA-P0-技术风险登记表.md` 主行）

| 编号 | 风险 | 等级 | 触发信号 | 降级路径 |
|---|---|---|---|---|
| **R-66** | JVMTI 手写 `JvmtiEnv` 函数表跨 JDK 版本错位（函数槽位随版本增减） | **T0** | 方法事件为空、或装载后目标 JVM 崩溃 | **已裁**：Rust 侧不写函数表，改 `cc` 编译 C 胶水（两臂 `jvmti.h` 均在位）。若 dylib 装载失败 ⇒ WP-P7-011 只交「装载 + 生命周期 + 安全控制」面并登记偏差，**不得用 JFR 采样冒充方法事件** |
| **R-67** | 真 JVM 在线测试不稳定（load 抖动、端口占用、Rosetta 下 JDK 8 慢） | T1 | 门禁随机红灯、flaky 超时 | 在线臂一律走 PoC 二进制（可 CONDITIONAL）；crate 集成测试**只用录制夹具 + 假 bridge**；`#[ignore]` 只用于需独占机器的测量类，计数变化写进清单不掩盖（`JPA-07-009 §6.2`） |
| **R-68** | 开销画像外推失真（本机 8 逻辑核 / APFS / 单盘 / 无容器） | T1 | 报告被读成通用结论 | `JPA-09-004 §17.4` 八项原则逐条落（固定版本/固定负载/固定参数/预热/重复/记环境/记工具版本/前后对比）；文档抬头写死「仅对本机本负载成立」（POC-08 并行度与 P6 `vm.loadavg` 两次失真同族） |
| **R-69** | JDK 兼容性矩阵只有 2/5 臂（21 arm64 + 8 x86_64），且 8 走 Rosetta 的 attach 跨架构行为未知 | T1 | 8 臂大面积失败；跨架构 PID 可见性异常 | 跨架构臂单独披露并标 **§16.4 PARTIALLY_SUPPORTED**；结论只按已实测两臂写；缺 11/17/25 与缺 Linux 走 R-13 / R-08 / R-18 同口径延续 |
| **R-70** | 在线数据泄敏感信息（真实 PID、用户名、完整命令行、堆转储） | **T0** | `redact-scan` 红 | 归档前洗白（**不得先归档再洗**）；Heap Dump 原始文件**不进 git**，只登记 sha256 + 大小 + 来源环境元数据（`JPA-07-009 §7.3`）；在线数据脱敏面比 P6 更大，故 `15-redact-scan` 必须 PASS |
| **R-71** | Bridge 子进程泄漏 / 僵尸（每个 collector 都可能起一个 java 进程） | T1 | 门禁轮后系统进程数增长 | 会话 `Drop` 必杀 + 空闲超时 + `kill` 前先看退出码；复用 `kernel::procres`；`26-bridge-build` 之后加**存活数断言**；泄漏用例判红 |
| **R-72** | PoC 后置导致「先射箭再画靶」（阈值随实现改） | T1 | 改阈值才过 | O3 纪律：**阈值先定（照 §4.8 与既有画像基线），数据后测**；改阈值才过即判 FAIL（沿用 P6 报告 D9 的「只换夹具不换阈值」，`JPA-07-009 §6.4`） |
| **R-73** | 37 步门禁轮耗时爆炸（在线臂每个都要起 JVM） | T2 | 单轮超预算、终端挂起 | 在线臂**串行**；夹具复用 `poc/poc-12-trace/java/TraceWorkload.java`（不新造在线负载、不重采 POC-12 以免覆写 P6 引用件）；长任务一律 `nohup` 后台 + 轮询日志（P6 的 2.3 GB sha256 挂起教训） |

---

## 8. Stage 0 出口门判定

| # | 出口条件 | 判据 | 状态 |
|---|---|---|---|
| E1 | GAP-2 定稿 | `JPA-07-009` 存在、451 行、六节定稿 + 三节占位、无空白节 | **达成**（§2.1） |
| E2 | 三处计划冲突裁定落盘 | §0.3 C1/C2/C3 均有「采哪侧 + 后果 + 偏差号」 | **达成** |
| E3 | 七条口径 O1~O7 唯一落盘处 | §0 表 + D-104~D-113 交叉引用一致 | **达成** |
| E4 | 三项 PoC 的 CONDITIONAL 门禁表 | §3 覆盖 12 个 WP 无遗漏、每行给「缺臂即 CONDITIONAL」 | **达成** |
| E5 | 环境事实与不可得清单当轮实测 | §4 每条有命令与实测值，无沿用上一轮数字 | **达成** |
| E6 | `SupportGrade` 口径有权威出处（不得只在计划里写一遍） | `docs/adr/JPA-ADR-008-在线能力与证据状态口径.md` 已建档（49 格投影表 + I1~I6） | **达成** |
| E7 | 周边件同步（P0-001 / P0-003 / 风险表 / P6 清单四处） | 四处均已落盘，历史判定只追加不改写 | **达成** |
| E8 | 台账 12 行 WP-P7-001~012 进 READY | `docs/reports/JPA-P1-工作包台账.csv` 追加 12 行（PoC 依赖项按 O3 标 CONDITIONAL） | **达成**（实测：12 行 × 14 字段全等；官方名取 `JPA-09-002 §12` 逐字） |
| E9 | 纯文档改动不重开门禁轮，但要留增量校验说明 | `src_digest` 口径只含 `*/src/*.rs`，Stage 0 未碰任何 `.rs` ⇒ 不开新轮，理由写进 P7 清单 §6（PD-29 同族） | **达成（以不跑为达成形态）** |

**判定：E1~E9 全部达成 ⇒ Stage 0 收口，WP-P7-001~012 进 READY，Stage 1 可开工。**本轮不动任何 `.rs`（纯文档改动），故不重开门禁轮（`JPA-07-009 §6.3` 的 `src_digest` 口径），基线仍是 P6 权威轮的 `2 330 / 0 / 120 / 5`。

---

## 9. 可复算命令

```bash
cd "$(git rev-parse --show-toplevel)"   # PD-62：原先硬编码本机绝对路径，换机（Linux 门禁轮 / CI）即不可复算

# E1 GAP-2 机械可检面（必须 451，且头两行自述 07-009）
wc -l "docs/JPA-07-009 测试与质量保障规范.md"
sed -n '1,3p' "docs/JPA-07-009 测试与质量保障规范.md"

# E2/E3/E6 冲突裁定与 ADR-008 在位
ls docs/adr/ | grep -c '^JPA-ADR-'            # 期望 9（000~008）
grep -c '^| ' docs/adr/JPA-ADR-008-在线能力与证据状态口径.md

# E5 环境事实复跑（不得凭记忆填）
/usr/libexec/java_home -V 2>&1 | grep -c '^    '   # 期望 3（JVM 条目数；末行是无缩进的 default 路径，不计入）
ls /Library/Java/JavaVirtualMachines/            # 期望恰两个：jdk1.8.0_202.jdk / temurin-21.jdk
for h in /Library/Java/JavaVirtualMachines/*/Contents/Home; do "$h/bin/java" -version 2>&1 | head -1; done
rustup target list --installed                 # 期望无 *-linux-*
docker info >/dev/null 2>&1 && echo RUNNING || echo NOT-RUNNING
for t in async-profiler perf dtrace; do command -v "$t" || echo "no $t"; done
grep -n 'tokio = {' -A 12 Cargo.toml           # Stage 1 后期望含 process、不含 net（D-112 改判结果）
# 表数四处的全集（D-117/PD-36 的复算依据：漏一处就是守护空转）
grep -rn 'table_count()' crates/storage/src crates/storage/tests | grep -c 'assert_eq\!'   # 期望 2
grep -c '^test result: ok' .scratch/p7s1-test2.log   # Stage 1 出口：132（P6 基线 120 + 7 crate 新目标）

# Stage 2 出口复算（D-120~D-123 / PD-37~39 的证据面）
grep -c 'pub const SPEC_TAGS' crates/domain/src/metric.rs crates/domain/src/diagnostic.rs crates/domain/src/capability.rs   # 期望 11 / 4 / 2
python3 - <<'PY'   # D-120：GRADE_TABLE 与测试侧 EXPECTED_GRADES 两份陈述共存
import pathlib,re
src=pathlib.Path('crates/domain/src/capability.rs').read_text()
tst=pathlib.Path('crates/domain/tests/enum_cardinality.rs').read_text()
print('GRADE_TABLE' in src, 'EXPECTED_GRADES' in tst, tst.count('SupportGrade::'))
PY
grep -n 'SchedulerState' crates/diagnostics/src/phase.rs | head -2                     # D-122
grep -n 'edge_preservation_is_unsatisfiable_and_why' crates/diagnostics/src/phase.rs   # D-121
grep -n 'JVM_INSTANCE_ID_ATTRIBUTE' crates/domain/src/metric.rs crates/data-access/src/entity_store/metric.rs   # D-123
h0=$(ls .git/hooks/ | grep -vc sample || true)                                        # PD-37：期望 0（不得私自装钩子绕门）
if test "$h0" != 0; then echo "断言失败：PD-37 仓库里装有非 sample 的钩子 $h0 个"; exit 1; fi
echo "PD-37 OK：.git/hooks 无自装钩子（门禁靠 CI 与人工，不靠本地 hook）"
cargo test --offline -p jpa-domain --test enum_cardinality                             # 期望 32 passed
cargo test --offline -p jpa-domain --test serde_contract                               # 期望 21 passed

# Stage 3 出口复算（D-124~D-132 / PD-40~41 的证据面）
grep -n '^pub struct BridgeResponse' -A 32 crates/collector-core/src/protocol.rs | grep -c '^.*    pub '   # D-124：11 = 10 业务字段 + unknown 保留位
grep -n 'MAX_INTEGER_DIGITS: usize' crates/collector-core/src/protocol.rs               # D-125：20 位
grep -c 'jpa-task' crates/collector-core/Cargo.toml                                      # D-126：这条边存在
grep -rn '^\s*use jpa_task::' crates/collector-core/src            # D-126 边界：期望恰好 2 行（resource + core::definition），注释里的反例串不算边
k0=$(grep -n 'fn probe_version' -A 4 crates/collector-core/src/bridge.rs | grep -c 'kill' || true)   # D-128：期望 0（不自行 kill）
if test "$k0" != 0; then echo "断言失败：D-128 的 probe_version 里出现自行 kill（$k0 处）"; exit 1; fi
echo "D-128 OK：probe_version 不自行 kill"
grep -c 'CancelReason::' crates/collector-core/src/lifecycle.rs                          # D-130：六径 + Unknown 的投影点
grep -n '^FUZZ_TARGETS=' scripts/quality-gate.sh | cut -d: -f1                           # D-132：实测行号（计划写 87）
ls fuzz/corpus/parse_bridge_frame | wc -l                                                # D-131：期望 26
bash -n scripts/quality-gate.sh && bash -n fuzz/seed-corpus.sh                            # 两个脚本都过语法门
cargo test --offline -p jpa-collector-core                                               # 期望 84 lib + 5 integration
cargo clippy --offline -p jpa-collector-core --all-targets --all-features -- -D warnings
(cd fuzz && cargo +nightly check --offline --all-targets)                                # PD-41：fuzz 目标纳入编译门

# Stage 4 出口复算（D-133~D-148 / PD-43~PD-46 的证据面）
grep -n 'pub fn decode_many' crates/collector-jmx/src/normalizer.rs                          # D-134：通配形状单点入口
grep -n 'pub const DEFAULT_STALE_TTL_MILLIS' crates/collector-jmx/src/adapter.rs             # D-135：30_000
grep -c -- '-encoding UTF-8' crates/collector-jmx/java/smoke.sh                              # D-136：期望 3（两臂编译 + 校验）
grep -c 'read_thread_info' crates/collector-jmx/java/com/jpa/bridge/JmxBridge.java            # D-137：Java 侧派发表 + 注释
grep -n 'pub fn thread_detail' crates/collector-jmx/src/bridge.rs                            # D-137：Rust 侧请求方法
grep -n 'D-139' poc/reports/POC-13-实验报告.md | head -2                                     # D-139：Notification 判 UNAVAILABLE 的落点
grep -n 'pub const IDENTITY_DRIFT_TOLERANT_MILLIS' crates/collector-jmx/src/adapter.rs       # D-140：5_000（推断阈值）
grep -n 'D-140' crates/collector-jmx/src/adapter.rs                                          # D-140 与 PD-46 撞车裁定的引用面
grep -n 'pub const DEFAULT_MAX_THREADS' crates/collector-jmx/src/adapter.rs                  # D-141：1_000
grep -n 'fn is_method_backed' crates/collector-jmx/src/metrics.rs                            # D-142：方法驱动的规则不发 getAttributes
grep -n 'let thread_detail_due =' crates/collector-jmx/src/adapter.rs                        # D-143：判定谓词而非无条件追加
grep -n 'cpuUsable' crates/collector-jmx/java/com/jpa/bridge/JmxBridge.java | head -1        # D-144：supported && enabled，桥不自开
grep -n 'threadStateName' crates/collector-jmx/java/com/jpa/bridge/JmxBridge.java | head -1  # D-145：枚举 → TabularData 的 name 列
grep -n '"int"' crates/collector-jmx/java/com/jpa/bridge/JmxBridge.java | head -1            # D-146：invoke 签名用类名
grep -n 'census_quality' crates/collector-jmx/src/metrics.rs | head -1                       # D-147：§13.1 标签落维度属性
ls crates/collector-jmx/examples/live_smoke.rs                                               # D-148：POC-13 的 Rust 臂落点
grep -c '^    "poc-' poc/Cargo.toml                                                          # D-148：members 仍 13（POC-13 无独立 crate）
python3 - <<'PY'                                                                             # PD-44：§8.4 的表由证据 JSON 算出，不手写
import json, pathlib
for f in ('POC-13-live-smoke-thread.json', 'POC-13-live-smoke-thread8.json'):
    d = json.load(open(pathlib.Path('poc/reports/data') / f))
    td, p = d['thread_detail'], d['poll']
    print(f, 'major', d['host_major'], 'rounds', d['rounds'], 'wall_ms', d['wall_ms'],
          'poll', p['count'], p['total_ms'], p['max_ms'], 'per_thread_points',
          td['per_thread_points'], 'states', td['states'], 'ledger', d['ledger_points'],
          'dropped', d['dropped_points'], 'verdict', d['verdict'])
PY
cargo test --offline -p jpa-collector-jmx                                                    # 期望 156 lib + 7 integration
cargo clippy --offline -p jpa-collector-jmx --all-targets --all-features -- -D warnings
grep -c 'redact "$POC_FMT_LOG"' scripts/verify-increment.sh                                 # PD-47：期望 1
r0=$(grep -c '/Users/' docs/reports/evidence/POST-DOCS-VERIFY-P7R4-poc-fmt.log || true)        # PD-47：期望 0
if test "$r0" != 0; then echo "断言失败：PD-47 该证据件仍含本机路径 $r0 行"; exit 1; fi
echo "PD-47 OK：P7R4 的 poc-fmt 证据件零本机路径"
if v48=$(grep -rl '/Users/' poc/reports/data/POC-13-live-smoke*.txt poc/reports/data/POC-14-*-arm-run*.txt); then
  echo "断言失败：PD-48 期望无输出的件里仍有本机路径"; echo "$v48"; exit 1
fi
echo "PD-48 OK：live-smoke 与 A/B 臂 run 件零本机路径"

# Stage 5 出口复算·第一批（D-149~D-166 / PD-49~PD-55 的证据面；逐条 rc=0）
grep -c '^    "poc-' poc/Cargo.toml                                                          # D-148 改判：members 13 → 14
cargo test --offline --manifest-path poc/Cargo.toml -p poc-13-jvm-online                      # 20 passed，零 JDK 依赖（门禁 08-poc-test 跑 --workspace）
cargo test --offline -p jpa-collector-attach                                                   # D-167 后为 156 lib + 7 integration（原 153 + 三条通道/画像用例）
cargo clippy --offline -p jpa-collector-attach --all-targets --all-features -- -D warnings
bash -n poc/poc-13-jvm-online/run-arms.sh && bash -n poc/poc-13-jvm-online/measure-jmx-arm.sh && bash -n crates/collector-attach/java/smoke.sh   # PD-54
bash -n scripts/quality-gate.sh                                                    # PD-55：scan_archive 改面后仍过语法门
grep -c 'POC-1\[34\]-\*' scripts/quality-gate.sh                                   # PD-55：期望 2（步骤清单注释 + scan_archive 的 glob 本体）
grep -c 'verify_redacted' crates/collector-attach/java/smoke.sh                     # PD-55：期望 2（定义 + 调用）
grep -c 'does not support the attach mechanism' crates/collector-attach/src/attach.rs crates/collector-attach/java/com/jpa/bridge/AttachBridge.java   # D-163：两套分拣表同针（期望 3 / 2）
grep -c 'NotAttachable' crates/collector-attach/src/attach.rs                                  # D-163：期望 8
grep -c 'self_jps_rows' poc/poc-13-jvm-online/src/discovery.rs                                 # D-164：期望 2
for a in jdk21 jdk8; do grep -o '"determinant": "[^"]*"' "poc/reports/data/POC-13-arms-${a}.json"; done   # D-156：两臂各 1 行且同值 `flag -l`
p0=$(grep -c '/Users/' poc/reports/data/POC-13-arms-jdk21.json poc/reports/data/POC-13-arms-jdk8.json poc/reports/data/POC-14-F-arm-*.txt | grep -vc ':0$' || true)   # D-165/PD-48：逐文件计数全 0
if test "$p0" != 0; then echo "断言失败：PD-48 有 $p0 件证据不是零命中"; exit 1; fi
echo "PD-48 OK：POC-13 两臂 JSON + POC-14 F 臂逐文件全 0 命中"
if v55=$(grep -rlE '/Users/|/home/' poc/reports/data/POC-13-* poc/reports/data/POC-14-*); then
  echo "断言失败：PD-55 归档面仍泄漏本机路径"; echo "$v55"; exit 1
fi
echo "PD-55 OK：POC-13/POC-14 归档面零本机路径（修前命中 POC-13-threaddump-\{jdk21,jdk8\}.txt 与 POC-13-attach-*.json；BRE 的竖线或一并改成扩展正则）"
python3 - <<'PY'   # D-165：环境档与全量数据件的解析普查（修前唯一红的是 POC-13-env.json）
import json, glob
bad = []
for f in glob.glob('poc/reports/data/*.json'):
    try:
        json.load(open(f))
    except Exception as e:
        bad.append((f, e))
print('parsed', len(glob.glob('poc/reports/data/*.json')), 'bad', bad)
assert not bad, bad
PY
python3 - <<'PY'   # PD-49 约束②：只引未登的集合差必须为空（数值比较，故不用 comm）
import re, pathlib, subprocess
doc = pathlib.Path('docs/reports/JPA-P7-入口门禁判定与合规偏差.md').read_text()
reg_d = {int(m) for m in re.findall(r'\*\*D-(\d+)\*\*', doc)}
reg_pd = {int(m) for m in re.findall(r'\*\*PD-(\d+)\*\*', doc)}
out = subprocess.run(['git', 'grep', '-hoE', 'D-1[0-9][0-9]|PD-[0-9]+', '--',
                      'crates', 'poc', 'scripts', 'fuzz', 'docs/reports/acceptance'],
                     capture_output=True, text=True).stdout.split()
ref_d = {int(t.split('-')[1]) for t in out if t.startswith('D-')}
ref_pd = {int(t.split('-')[1]) for t in out if t.startswith('PD-')}
print('只引未登 D:', sorted(d for d in ref_d - reg_d if d >= 104))
print('只引未登 PD:', sorted(p for p in ref_pd - reg_pd if p >= 31))
assert not [d for d in ref_d - reg_d if d >= 104] and not [p for p in ref_pd - reg_pd if p >= 31]
PY
grep -c '^11. \*\*F 臂的两条专有限制' poc/reports/POC-14-实验报告.md                          # POC-14 §12 第 11 条（期望 1）
grep -c '^### 9.6 F 臂' poc/reports/POC-14-实验报告.md                                          # POC-14 §9.6（期望 1）
grep -c '^### 附：证据文件清单' poc/reports/POC-13-实验报告.md                                  # POC-13 附节标题唯一（期望 1）

# Stage 5 出口复算·第二批（D-167 / PD-56 / PD-57 / PD-58：`capability_profile` 落库面收口）
grep -c 'impl EntityMapping for ' crates/data-access/src/entity_store/capability.rs                  # D-119 要求的写入方：期望 1
cat crates/data-access/src/entity_store.rs crates/data-access/src/entity_store/*.rs | grep -c 'impl EntityMapping for '   # 守护口径总数：期望 28
grep -c 'mapped >= 28' crates/application/tests/architecture_guard.rs                                # 门槛 27 → 28 已落：期望 1
grep -c 'entity_store/capability.rs' crates/application/tests/architecture_guard.rs                  # 守护必须读新分文件（路径 + 判红文案）：期望 2
grep -c '#\[test\]' crates/data-access/tests/entity_store.rs                                          # 集成用例数与守护断言同步：期望 28
grep -c 'pub enum CapabilityProbeSource' crates/domain/src/capability.rs                             # D-167①：新词表唯一住处（domain）：期望 1
c0=$(grep -cE 'CapabilityProbeSource::SourceKind|use jpa_kernel::SourceKind' crates/domain/src/capability.rs || true)   # 未复用 kernel::SourceKind：期望 0（BSD grep 的 BRE 不认 \|，故改 -E）
if test "$c0" != 0; then echo "断言失败：D-167 的旧写法仍残留 $c0 处"; exit 1; fi
echo "D-167 OK：SourceKind 只有 kernel 复用面一处来源"
grep -cE '^fn (jcmd|jmx|external|procfs)_channel' crates/collector-attach/src/capabilities.rs         # D-167③：四个装配点：期望 4
grep -c 'with_source(CapabilityProbeSource::' crates/collector-attach/src/capabilities.rs             # 通道标注站点（含用例侧）：期望 10
u0=$(grep -n 'unprobed_entry' crates/collector-attach/src/capabilities.rs | grep -c 'with_source' || true)   # 未探测臂不得被连带标通道：期望 0
if test "$u0" != 0; then echo "断言失败：D-167④ 未探测臂被连带标通道 $u0 处"; exit 1; fi
echo "D-167④ OK：未探测臂不被标通道"
python3 - <<'PY2'   # PD-57：§6 表列数普查（修前 PD-52~PD-55 四行只有三列）
import re, pathlib
lines = pathlib.Path('docs/reports/JPA-P7-入口门禁判定与合规偏差.md').read_text().split('\n')
def n(l): return len(re.split(r'(?<!\\)\|', l)) - 1
bad = [(i+1, n(l)) for i, l in enumerate(lines) if l.startswith('| **PD-') and n(l) != 5]
print('PD 行数', sum(1 for l in lines if l.startswith('| **PD-')), '列数异常', bad)
assert not bad, bad
PY2
python3 -c "import csv; rows=list(csv.reader(open('docs/reports/JPA-P1-工作包台账.csv'))); bad=[(i+1,len(r)) for i,r in enumerate(rows) if r and len(r)!=14]; print('台账行', len(rows), '列数异常', bad); assert not bad, bad"   # PD-58：台账必须逐行 14 列
cargo test --offline -p jpa-domain --lib                                                               # D-167 后期望 282 passed（PD-56 修正前该轮为 281/1）

# Stage 6 出口复算（D-168~D-188 / PD-59~PD-61：collector-jfr 四模块 + C/G 两臂取证）
cargo test --offline -p jpa-collector-jfr --lib 2>&1 | tail -1        # 期望 167 passed; 0 failed
grep -c '#\[test\]' crates/collector-jfr/src/command.rs crates/collector-jfr/src/policy_templates.rs crates/collector-jfr/src/recording/tests.rs crates/collector-jfr/src/heap_dump/tests.rs   # 22 + 23 + 72 + 50 = 167（PD-59 的基数面）
python3 - <<'PY3'   # D-175~D-177 的四段用例分布（报告 §9.8 写的是 7/9/15/14/5，此处复算）
import re, io
lines = io.open('crates/collector-jfr/src/heap_dump/tests.rs', encoding='utf-8').read().split('\n')
sec, c = None, {}
for l in lines:
    if l.startswith('// \u2500'):
        m = re.search(r'\u6bb5\s*(\d)|(\u56db\u6bb5\u987a\u5e8f)', l)
        sec = ('\u6bb5' + m.group(1)) if m and m.group(1) else '\u56db\u6bb5'
        c.setdefault(sec, 0)
    if '#[test]' in l and sec:
        c[sec] += 1
print(c, 'sum', sum(c.values()))
assert c == {'\u6bb51': 7, '\u6bb52': 9, '\u6bb53': 15, '\u6bb54': 14, '\u56db\u6bb5': 5} and sum(c.values()) == 50, c
PY3
cargo clippy --offline -p jpa-collector-jfr --all-targets -- -D warnings 2>&1 | tail -1   # 期望无诊断
if ! bash -n poc/poc-13-jvm-online/jfr-arms.sh; then echo "断言失败：jfr-arms.sh 不可解析"; exit 1; fi
echo "jfr-arms syntax OK"    # D-180/PD-60：脚本必须可解析（用 if + exit，`cmd && echo` 在 set -e 下失败不中止）
for f in poc/reports/data/POC-14-C-arm-jdk21-calls.tsv poc/reports/data/POC-14-C-arm-jdk8-calls.tsv poc/reports/data/POC-14-G-arm-jdk21-calls.tsv poc/reports/data/POC-14-G-arm-jdk8-calls.tsv; do awk -F'\t' -v F="$f" '{if (NF!=3) print F": BAD NF="NF}' "$f"; done   # D-180：四件必须逐行 3 列（修前全是 1 列假 TSV）
grep -c '^' poc/reports/data/POC-14-C-arm-jdk21-calls.tsv poc/reports/data/POC-14-C-arm-jdk8-calls.tsv    # D-170/D-181/D-183/D-186 依赖的行数：各 13
grep -c '^' poc/reports/data/POC-14-G-arm-jdk21-calls.tsv poc/reports/data/POC-14-G-arm-jdk8-calls.tsv    # 各 8
! grep -rl '/Users/\|/home/' poc/reports/data/POC-14-C-arm-* poc/reports/data/POC-14-G-arm-*                 # PD-55/D-165 同族：期望无输出
n=$(git ls-files poc | grep -cE '\.(hprof|jfr)$' || true)
if test "$n" != 0; then echo "断言失败：入库了 $n 个 .hprof/.jfr（R-70）"; exit 1; fi
echo "R-70 OK：入库 hprof/jfr = $n"   # 期望 0；`|| true` 只压退码，grep 自己已打印计数
grep -c 'absoluteChunkEnd=171866' poc/reports/data/POC-14-C-arm-jdk8.txt                                   # D-187：8 臂链末端与 file_size=395864 的差额是前进证据
grep -c 'magic=ABSENT' poc/reports/data/POC-14-C-arm-jdk8.txt                                             # 同上：链在此断开
grep -c 'FLR0 出现次数=2' poc/reports/data/POC-14-C-arm-jdk21.txt                                          # 21 臂「链上 1 块 / 魔数 2 次」
grep -c 'No limit specified, using maxsize=250MB as default' poc/reports/data/POC-14-C-arm-jdk21.txt      # D-181
grep -c 'Java Flight Recorder not enabled' poc/reports/data/POC-14-C-arm-jdk8.txt                          # D-169 前半
grep -c 'Unknown argument .filename. in diagnostic command' poc/reports/data/POC-14-C-arm-jdk21.txt        # D-179 参数级
grep -c 'Unknown diagnostic command' poc/reports/data/POC-14-C-arm-jdk8.txt                                # D-179 命令级
awk -F'\t' '$2==1{n++} END{print "G8 rc=1 条数:", n+0}' poc/reports/data/POC-14-G-arm-jdk8-calls.tsv      # D-177：期望 3（-overwrite、-gz、缺 filename）
awk -F'\t' '$2==1{n++} END{print "G21 rc=1 条数:", n+0}' poc/reports/data/POC-14-G-arm-jdk21-calls.tsv     # 期望 1（只有缺 filename；File exists / nodir 全 rc=0）
grep -c 'The argument .filename. is mandatory' poc/reports/data/POC-14-G-arm-jdk21.txt                     # 两臂唯一完全一致的一条（平台矩阵 §3 第 6 行）
grep -c '2e32 0000 0000 0800' poc/reports/data/POC-14-G-arm-jdk21.txt                                      # D-176：代际只在第 19~20 字节（21 = 1.0.2）；hexdump 的 ASCII 列只到 `JAVA PROFILE 1.0`，故按 hex 行取证
grep -c '2e31 0000 0000 0800' poc/reports/data/POC-14-G-arm-jdk8.txt                                        # 同上（8 = 1.0.1）
grep -c 'head16=4a4156412050524f46494c4520312e30' poc/reports/data/POC-14-G-arm-jdk21.txt poc/reports/data/POC-14-G-arm-jdk8.txt   # D-176 反证：两臂 head16 相同（各 2 行 hprof/hprof-all；gzip 那份 head 不同故不计）
grep -c 'mode=-rw-------' poc/reports/data/POC-14-G-arm-jdk21.txt                                          # D-178：21 臂三份 heap dump 全 0600
grep -c 'mode=-rw-------' poc/reports/data/POC-14-G-arm-jdk8.txt                                           # 8 臂两份同样 0600
grep -c 'mode=-rw-r--r--' poc/reports/data/POC-14-C-arm-jdk21.txt                                          # D-178：JFR 产物 0644（同 JDK 不同产物权限）
grep -c '1f8b08100000000004004850524f4620' poc/reports/data/POC-14-G-arm-jdk21-artifacts.tsv               # D-177：-gz 产真 gzip（magic 1f8b + 内容含 HPROF）
grep -c 'included_garbage' crates/collector-jfr/src/heap_dump.rs                                           # D-174：按实际语句 token 判定的字段（声明 + 赋值 + 披露 + doc）
grep -c 'the_all_artifact_is_registered_from_the_statement_actually_sent' crates/collector-jfr/src/heap_dump/tests.rs   # D-174 的专属用例（含反证）
grep -c 'transport().calls().is_empty' crates/collector-jfr/src/heap_dump/tests.rs                         # 段 2 绕过的最坏形态反证（未过评估零发包）
grep -c 'pub const HPROF_HEAD_BYTES: usize = 32;' crates/collector-jfr/src/heap_dump.rs                    # D-176/PD-59：不是 16
python3 - <<'PY4'   # PD-59 的根因面：from_head 必须先按 NUL 截断再解码
import io, re
src = io.open('crates/collector-jfr/src/heap_dump.rs', encoding='utf-8').read()
body = src[src.index('fn from_head'):]
body = body[:body.index('\n    }')]
assert 'from_utf8_unchecked' not in body, '不得用 unchecked'
assert 'from_utf8(head)' not in body, 'from_head 不得对全缓冲解码（PD-59 的根因形状）'
assert 'position(|byte| *byte == 0)' in body and 'from_utf8(title)' in body, body[:400]
print('from_head 有 NUL 边界处理')
PY4
python3 - <<'PY5'   # D 表列数普查（本轮新增 D-168~D-187 二十行，必须逐行 4 竖线 = 3 列）
import re, io
lines = io.open('docs/reports/JPA-P7-入口门禁判定与合规偏差.md', encoding='utf-8').read().split('\n')
def n(l): return len(re.split(r'(?<!\\)\|', l)) - 1
d = [l for l in lines if l.startswith('| **D-')]
bad = [(l[:14], n(l)) for l in d if n(l) != 4]
print('D 行数', len(d), '列数异常', bad)
assert not bad, bad
PY5
python3 - <<'PY6'   # PD-61：编号撞车的机械检出——只引未登集合差必须为空
import re, io, subprocess
doc = io.open('docs/reports/JPA-P7-入口门禁判定与合规偏差.md', encoding='utf-8').read()
reg_d = {int(m) for m in re.findall(r'\*\*D-(\d+)\*\*', doc)}
reg_pd = {int(m) for m in re.findall(r'\*\*PD-(\d+)\*\*', doc)}
out = subprocess.run(['git', 'grep', '-hoE', 'D-1[0-9][0-9]|PD-[0-9]+', '--',
                      'crates', 'poc', 'scripts', 'fuzz', 'docs/reports/acceptance'],
                     capture_output=True, text=True).stdout.split()
ref_d = {int(t.split('-')[1]) for t in out if t.startswith('D-')}
ref_pd = {int(t.split('-')[1]) for t in out if t.startswith('PD-')}
print('D 已登', len(reg_d), '最大', max(reg_d), '| 只引未登 D', sorted(d for d in ref_d - reg_d if d >= 104))
print('PD 已登', len(reg_pd), '最大', max(reg_pd), '| 只引未登 PD', sorted(p for p in ref_pd - reg_pd if p >= 31))
assert not [d for d in ref_d - reg_d if d >= 104]
assert not [p for p in ref_pd - reg_pd if p >= 31]
PY6
grep -c '^| ' docs/reports/evidence/P7-JVM-平台矩阵.md                     # 平台矩阵件在位（计划 §Stage 6 附带补验）
grep -c '未验证' docs/reports/evidence/P7-JVM-平台矩阵.md                    # §5 的未覆盖档位必须逐行记「未验证」而非「通过」
grep -cE '^### 9\.[789] |^### 10\.[23] ' poc/reports/POC-14-实验报告.md         # POC-14 的 §9.7/§9.8/§9.9/§10.2/§10.3 五节标题（Stage 6 时期期望 3，Stage 7 补 §9.9/§10.3 后为 5）
hits=$(grep -c 'Recording not found' poc/reports/data/POC-14-C-arm-jdk21.txt poc/reports/data/POC-14-C-arm-jdk8.txt poc/reports/data/POC-14-G-arm-jdk21.txt poc/reports/data/POC-14-G-arm-jdk8.txt | awk -F: '{s+=$2} END{print s+0}')
if test "$hits" != 0; then echo "断言失败：四件证据命中 Recording not found 共 $hits"; exit 1; fi
echo "四件证据 0 命中 Recording not found"   # 报告写作纪律反例：四件全 0，故报告不得出现本串（与下一行配对；用 if+exit 而非 test && echo，后者在 set -e 下失败不会中止）
cnt=$(grep -c 'Recording not found' poc/reports/POC-14-实验报告.md || true)
if test "$cnt" != 0; then echo "断言失败：报告出现 Recording not found（cnt=$cnt）"; exit 1; fi
echo "报告未出现该串 OK（cnt=$cnt）"   # 证据里没有的串不得出现在报告里。注意不可写 `grep -c ... || echo 0`：无命中时 grep 已打印 0 并退 1，`|| echo 0` 会再补一行，取到的是 "0\n0" 使断言恒假
grep -c 'reply.stdout.contains("未到 EOF")' crates/collector-jfr/src/command.rs                 # D-188②：结构披露判据（时序无关）
grep -c '!std::path::Path::new(&marker).exists()' crates/collector-jfr/src/command.rs           # D-188①：顺序见证——返回时孙进程必须还没落见证文件
grep -c 'elapsed < CHANNEL_TIMEOUT / 2' crates/collector-jfr/src/command.rs                      # D-188③：墙钟界由通道超时推导，不是写死的 3 s
grep -c 'GRANDCHILD_HOLD_SECS' crates/collector-jfr/src/command.rs                               # D-188①：夹具常量在位（期望 4：声明 + 脚本 + 两条判据文案）
w1=$(grep -cE '只换夹具|墙钟上界不得单独承担反证义务|阈值必须是可推导量|同机并发是墙钟判据的已知干扰源' docs/JPA-07-009*.md)
w2=$(grep -c 'D-188\*\* 回写' docs/JPA-07-009*.md)
if test "$w1" != 5 || test "$w2" != 3; then echo "断言失败：§6.4 回写行数 $w1（期望 5）/ 带 D-188 标签的行数 $w2（期望 3）"; exit 1; fi
echo "D-188④ 规范回写在位：$w1 行命中四条纪律词，其中 $w2 行带 D-188 标签"   # 5 = 新三条 + 原「只换夹具」条 + §10 出口清单第 5 条同词

python3 - <<'PY7'   # PD-62 + PD-69：两张表都普查，各自列数不同（PD 4 列 / D 3 列）+ 号段连续
import re, io
lines = io.open('docs/reports/JPA-P7-入口门禁判定与合规偏差.md', encoding='utf-8').read().split('\n')
def n(l): return len(re.split(r'(?<!\\)\|', l)) - 1   # 只有转义成 \| 的竖线不算列边界
pd = [l for l in lines if re.match(r'\| \*\*PD-\d+\*\*', l)]
dd = [l for l in lines if re.match(r'\| \*\*D-\d+\*\*', l)]
bad = [(l[:12], n(l)) for l in pd if n(l) != 5] + [(l[:12], n(l)) for l in dd if n(l) != 4]
print('PD 行数', len(pd), 'D 行数', len(dd), '列数异常', bad)
assert not bad, bad
# PD-69 的实质：首版只查 PD 表⇒D-215 / D-222 的裸竖线破坏渲染而无人报红
num = lambda l, tag: int(re.match(r'\| \*\*' + tag + r'(\d+)\*\*', l).group(1))
assert [num(l, 'PD-') for l in pd] == list(range(31, 31 + len(pd))), 'PD 表盘不连续（缺号 = 表盘本身不完整）'
assert [num(l, 'D-') for l in dd] == list(range(104, 104 + len(dd))), 'D 表盘不连续'
print('PD-62/PD-69 OK：两表列数齐、PD 31~{} / D 104~{} 号段连续'.format(30 + len(pd), 103 + len(dd)))
PY7
if grep -rn "$HOME" docs/reports/JPA-P7-入口门禁判定与合规偏差.md docs/reports/evidence/P7-JVM-平台矩阵.md poc/reports/POC-14-实验报告.md; then echo "断言失败：入库文档里出现本机 home 路径（PD-62）"; exit 1; fi
echo "PD-62 OK：入口文档 + 平台矩阵 + POC-14 报告三件零本机路径"
# P7R6 增量门（docs/reports/evidence/POST-DOCS-VERIFY-P7R6.txt）：DRIFT 必须逐条归因才可继续
grep -c 'fmt=PASS clippy=PASS(rc=0) test=PASS(rc=0)' docs/reports/evidence/POST-DOCS-VERIFY-P7R6.txt                              # 期望 1（首跑是 test=FAIL(rc=101)，红项见 D-188）
grep -c '证据时效=FRESH' docs/reports/evidence/POST-DOCS-VERIFY-P7R6.txt                                                            # 期望 1
grep -c '测试总量：2953 passed / 135 个测试目标 / 5 ignored / 0 failed' docs/reports/evidence/POST-DOCS-VERIFY-P7R6.txt             # 主四式：2786 + 167（D-188 后仍 167）
grep -c 'poc 测试总量：504 passed / 46 个测试目标 / 5 ignored / 0 failed' docs/reports/evidence/POST-DOCS-VERIFY-P7R6.txt            # poc workspace 无回归
E6=docs/reports/evidence
added6=$(comm -13 $E6/POST-DOCS-VERIFY-P7R6-leaf-base.txt $E6/POST-DOCS-VERIFY-P7R6-leaf.txt | wc -l | tr -d ' ')
removed6=$(comm -23 $E6/POST-DOCS-VERIFY-P7R6-leaf-base.txt $E6/POST-DOCS-VERIFY-P7R6-leaf.txt | wc -l | tr -d ' ')
if test "$added6" != 167 || test "$removed6" != 0; then echo "DRIFT 归因不成立：增 $added6 / 删 $removed6"; exit 1; fi
cargo test --offline -p jpa-collector-jfr --lib -- --list 2>/dev/null | grep ': test$' | sed 's/: test$//' | awk -F'::' '{print $NF}' | LC_ALL=C sort > /tmp/p7r6-jfr-leaf.txt
leak6=$(comm -13 /tmp/p7r6-jfr-leaf.txt <(comm -13 $E6/POST-DOCS-VERIFY-P7R6-leaf-base.txt $E6/POST-DOCS-VERIFY-P7R6-leaf.txt | LC_ALL=C sort) | wc -l | tr -d ' ')
if test "$leak6" != 0; then echo "DRIFT 里有不属于 collector-jfr 的用例名 $leak6 条"; exit 1; fi
echo "DRIFT 归因 OK：新增 $added6 条全为 collector-jfr（command 22 + policy_templates 23 + recording/tests 72 + heap_dump/tests 50），删除 $removed6 条 ⇒ 无改名、无丢失"
grep -c 'a_grandchild_holding_the_pipe_does_not_block_the_caller' docs/reports/evidence/POST-DOCS-VERIFY-P7R6-test.log              # D-188 的红项本轮转绿且留在证据里

# ===== Stage 7 出口复算（D-195~D-222 / PD-63~PD-71：diagnostics + agent-jvmti + E 臂两代真机取证）=====
python3 - <<'PY8'   # PD-63 + PD-68：判定单位是「文档表盘命中」，且对账脚本不得留号段盲区
import re, io, subprocess
paths = ['crates', 'poc', 'scripts', 'fuzz', 'docs/reports/acceptance']
doc = io.open('docs/reports/JPA-P7-入口门禁判定与合规偏差.md', encoding='utf-8').read()
reg_d = {int(m) for m in re.findall(r'\*\*D-(\d+)\*\*', doc)}
reg_pd = {int(m) for m in re.findall(r'\*\*PD-(\d+)\*\*', doc)}
files = subprocess.run(['git', 'grep', '--untracked', '-l', 'D-', '--'] + paths,
                       capture_output=True, text=True).stdout.split()
ref_d, ref_pd = set(), set()
for f in files:
    t = io.open(f, encoding='utf-8', errors='replace').read()
    # 号段无关：首版写 `D-1[0-9][0-9]` 只覆盖 D-100~199，对 D-200~D-222 整段失明（PD-68）
    ref_d |= {int(m.group(1)) for m in re.finditer(r'(?<![A-Za-z0-9])D-(\d{3})(?!\d)', t)}
    ref_pd |= {int(m.group(1)) for m in re.finditer(r'(?<![A-Za-z0-9])PD-(\d+)', t)}
print('扫描件数', len(files), '| 引用面 D', len(ref_d), 'PD', len(ref_pd), '| 已登 D', len(reg_d), 'PD', len(reg_pd))
# 非空判定必须与「本轮代码是否已 staged」无关：PD-68 的次生项，旧写法在 git add 之后必判假
assert len(files) >= 200, '扫描面过小 ⇒ 路径写错或对账整体失效'
assert max(ref_d) >= 221, '引用表盘没推进到 Stage 7 尾部 ⇒ 号段正则又写窄了'
assert len([d for d in ref_d if d >= 200]) >= 15, 'D-200+ 这族在引用面里几乎不存在 ⇒ 正则未修'
assert len(ref_d) >= 40 and len(ref_pd) >= 12, '引用样本量过小 ⇒ 拿空集合判绿就是假绿'
assert not [d for d in ref_d - reg_d if d >= 104], sorted(d for d in ref_d - reg_d if d >= 104)
assert not [p for p in ref_pd - reg_pd if p >= 31], sorted(p for p in ref_pd - reg_pd if p >= 31)
print('PD-63/PD-68 OK：只引未登集合为空，且 D-200~D-222 确在引用面内（代码注释只引流程类 PD，故 16 条）')
PY8
git grep --untracked -c 'median_supported_by_majority' -- poc/poc-14-diag-safety/src poc/reports/data | cat   # PD-65 新名必须在位
oldn=$(git grep --untracked -l 'samples_not_wildly_scattered' -- poc crates fuzz scripts | wc -l | tr -d ' ')
if test "$oldn" != 0; then echo "断言失败：旧判据名仍出现在代码/证据面 $oldn 件"; exit 1; fi
echo "PD-65 OK：新名在位、代码与证据面旧名零命中（本文件 §6 PD-65 行保留旧名是有意的历史记录）"
grep -c 'find "$f" -type f ! -name .*.class.' scripts/quality-gate.sh        # PD-66：目录展开必须还在（删了就等于重新失明）
grep -c 'expanded\[@\]+"${expanded\[@\]}"' scripts/quality-gate.sh             # PD-67：bash 3.2 空数组护（本机 /bin/bash 是 3.2.57）
n1=$(find poc/reports/data/POC-14-E-arm -type f ! -name '*.class' | wc -l | tr -d ' ')
n2=$(find poc/reports/data/POC-14-E-arm-jdk8 -type f ! -name '*.class' | wc -l | tr -d ' ')
if test "$n1" != 77 || test "$n2" != 50; then echo "断言失败：D-222 目录形态件数 $n1/$n2（期望 77/50）"; exit 1; fi
leak=$(grep -rl '/Users/' poc/reports/data/POC-14-E-arm poc/reports/data/POC-14-E-arm-jdk8 | wc -l | tr -d ' ')
if test "$leak" != 0; then echo "断言失败：D-221 证据件仍含本机 home 路径 $leak 件"; exit 1; fi
echo "D-221/D-222 OK：E 臂两目录展开后共 $((n1 + n2)) 件文本，扫描 0 泄漏"
git check-ignore -q poc/reports/data/POC-14-E-arm/classes-g/TraceTarget.class && echo "D-222 OK：夹具编译产出不入库"
grep -c '^fn redact' poc/poc-14-diag-safety/src/main.rs                       # D-221：redact + redact_tree 两个定义（期望 2）
grep -c '    fn redact_' poc/poc-14-diag-safety/src/main.rs                  # D-221：脱敏用例 5 条（含「与门禁 sed 同终止符」那条）
python3 - <<'PY9'   # D-221：两侧终止符集合必须逐项相同（漂移就是「自认为洗干净」与「扫描报泄漏」分叉）
import re, io
gate = io.open('scripts/quality-gate.sh', encoding='utf-8').read()
rule = gate[gate.index('s|/Users/'):]
seg = rule.split('|')[1]                                # '/Users/[^/[:space:]":,;)]*'
assert seg.startswith('/Users/[^') and seg.endswith(']*'), seg
body = seg[len('/Users/[^'):-2].replace('[:space:]', '')   # 剔掉 POSIX 类名，余下字面终止符
side_gate = set(body)
assert '[:space:]' in seg, '门禁规则不再覆盖空白 ⇒ 本断言需同步'
rust = io.open('poc/poc-14-diag-safety/src/main.rs', encoding='utf-8').read()
i0 = rust.index('fn is_delim')
side_rust = set(re.findall(r"'\\?(.)'", rust[i0:i0 + 160]))   # \\? 吃 Rust 源码里的 '\"' 转义，漏了就把 " 判成不覆盖
assert 'is_whitespace' in rust[i0:i0 + 160], 'Rust 侧不再覆盖空白 ⇒ 本断言需同步'
assert side_gate == side_rust, ('终止符集合不一致', sorted(side_rust), sorted(side_gate))
print('D-221 OK：两侧终止符集合完全相同 =', sorted(side_rust), '+ 空白')
PY9
AGENT=crates/agent-jvmti/src/jvmti_agent.c
if test "$(grep -c 'pthread_detach(pthread_self())' $AGENT)" != 2; then echo "断言失败：D-211 去 join 化的两个自有线程 detach 命中不为 2"; exit 1; fi
if test "$(grep -cE 'g_flusher_joined|g_reader_joined|g_reader_started|g_threads_started' $AGENT)" != 0; then echo "断言失败：D-211 的四个旧交接量未删净"; exit 1; fi
grep -c 'THREAD_EXIT_WAIT_MS' $AGENT                                          # D-211：有界等待上界在位
grep -c 'stop_wait_us' $AGENT                                                 # D-211：残差披露行在位
for d in poc/reports/data/POC-14-E-arm poc/reports/data/POC-14-E-arm-jdk8; do
  sw=$(grep -l 'stop_wait_us' "$d"/*.err | wc -l | tr -d ' ')
  bs=$(grep -h 'stop_wait_us' "$d"/java-cost-baseline*.err | wc -l | tr -d ' ')
  if test "$bs" != 0; then echo "断言失败：$d 的基线臂（未装 agent）不应有退出账行"; exit 1; fi
  echo "D-211 证据：$d 命中 stop_wait_us 的件数 $sw（基线臂 0）"
done
grep -c 'RESOLVE_MAX_ATTEMPTS' $AGENT                                         # D-209：有界补扫上界
grep -c 'g_probes_multi_loader' $AGENT                                        # D-199：多 loader 计数
grep -c 'JPA_CB_JNI' $AGENT                                                   # D-200：typedef 宏对
grep -c 'jpa_agent_on_attach' $AGENT                                          # D-195/D-201：内部名与转发
grep -c 'g_cb_class_load' $AGENT                                              # D-208：三个回调命中计数
grep -c 'block_handoff' $AGENT                                                # D-206：同线程 FIFO 承诺
grep -c 'log_probe_account' $AGENT                                            # D-207：load/final 两个时刻
grep -c 'no_mangle' crates/agent-jvmti/src/lib.rs                             # D-201：导出面（期望 7：三个 agent 入口 + 其它）
grep -c 'is_none_or' poc/poc-14-diag-safety/src/arms.rs                        # D-219：「收到就必须为零」三处（discard 1 + dropped/overflow 2；跨行写法不能当锚点）
grep -c 'warm_calls' poc/poc-14-diag-safety/src/agent.rs                      # D-220：预热计数
grep -c 'warmCalls' poc/poc-14-diag-safety/src/arms.rs                        # D-220：自报行与判据
grep -c 'expect_records' poc/poc-14-diag-safety/src/arms.rs                   # D-220：命中臂期望事件数 = 2×(calls+warm)
python3 - <<'PY10'  # D-210/D-218：E3 两臂的 jcmd 返回码形状不同，且两侧各 48 条判据零未成立
import json, io
case = {'poc/reports/data/POC-14-E-arm/POC-14-E-arm.json': 'return code: 98',
        'poc/reports/data/POC-14-E-arm-jdk8/POC-14-E-arm.json': 'Unknown diagnostic command'}
for path, needle in case.items():
    d = json.load(io.open(path, encoding='utf-8'))
    checks = [(v['arm'], len(v['checks']), sum(1 for c in v['checks'] if not c['ok'])) for v in d['verdicts']]
    total = sum(c[1] for c in checks); failed = sum(c[2] for c in checks)
    raw = io.open(path, encoding='utf-8').read()
    assert total == 48, (path, checks)
    assert failed == 0, (path, checks)
    assert raw.count(needle) >= 3, (path, needle, raw.count(needle))
    assert 'target_jvm_survives' in raw, path
    print(path, '判据', total, '未成立', failed, 'reps', d['reps'], 'needle×', raw.count(needle))
PY10
grep -c 'pub const SECURITY_EXPERIMENTS: \[(&str, &str); 8\]' crates/diagnostics/src/policy/security.rs   # §17.5 八项清单基数 8
grep -c 'fn the_eight_experiment_labels_are_all_pinned_by_a_real_test' crates/diagnostics/tests/safety_experiments.rs  # D-202：表↔用例对账自锚
wc -l docs/reports/baseline/P7-诊断开销画像.md
grep -c '仅对本机本负载成立' docs/reports/baseline/P7-诊断开销画像.md            # 计划 §风险表「开销画像外推失真」的硬要求
grep -c '^| [A-G] | ' docs/reports/baseline/P7-诊断开销画像.md                    # 七臂逐行（期望 7，D 臂写「未测」而不是留空）
if grep -n "$HOME" docs/reports/baseline/P7-诊断开销画像.md; then echo "断言失败：画像文档出现本机 home 路径"; exit 1; fi
echo "PD-62 OK：画像文档零本机路径"
# P7R7 增量门（docs/reports/evidence/POST-DOCS-VERIFY-P7R7.txt）：本轮四式 + DRIFT 逐条归因
grep -c 'fmt=PASS clippy=PASS(rc=0) test=PASS(rc=0)' docs/reports/evidence/POST-DOCS-VERIFY-P7R7.txt   # 期望 2（主 + poc；poc 首跑 clippy=FAIL(rc=101)，7 处红项见下条）
grep -c '证据时效=FRESH' docs/reports/evidence/POST-DOCS-VERIFY-P7R7.txt                                  # 期望 1（src_digest 首尾同值 ⇒ 测完没再改源码）
grep -c '测试总量：3357 passed / 137 个测试目标 / 7 ignored / 0 failed' docs/reports/evidence/POST-DOCS-VERIFY-P7R7.txt
grep -c 'poc 测试总量：517 passed / 49 个测试目标 / 5 ignored / 0 failed' docs/reports/evidence/POST-DOCS-VERIFY-P7R7.txt
E7=docs/reports/evidence
added7=$(comm -13 $E7/POST-DOCS-VERIFY-P7R7-leaf-base.txt $E7/POST-DOCS-VERIFY-P7R7-leaf.txt | wc -l | tr -d ' ')
removed7=$(comm -23 $E7/POST-DOCS-VERIFY-P7R7-leaf-base.txt $E7/POST-DOCS-VERIFY-P7R7-leaf.txt | wc -l | tr -d ' ')
if test "$added7" != 404 || test "$removed7" != 0; then echo "DRIFT 条数不吻合：增 $added7（期望 404）/ 删 $removed7（期望 0）"; exit 1; fi
# PD-70：归因两侧一律去重（不去重时同名用例的第二份会冒充"归因不掉的泄漏"）；条数口径仍用上面的原样值
comm -13 $E7/POST-DOCS-VERIFY-P7R7-leaf-base.txt $E7/POST-DOCS-VERIFY-P7R7-leaf.txt | LC_ALL=C sort -u > /tmp/p7r7-added-leaf.txt
for c in jpa-diagnostics jpa-agent-jvmti; do
  cargo test --offline -p "$c" --all-features -- --list 2>/dev/null | grep ': test$' | sed 's/: test$//' | awk -F'::' '{print $NF}'
done | LC_ALL=C sort -u > /tmp/p7r7-s7-leaf.txt
leak7=$(comm -13 /tmp/p7r7-s7-leaf.txt /tmp/p7r7-added-leaf.txt | wc -l | tr -d ' ')
if test "$leak7" != 0; then echo "DRIFT 里有不属于 Stage 7 的用例名：$(head -3 /tmp/p7r7-added-leaf.txt)"; exit 1; fi
if test "$(wc -l < /tmp/p7r7-added-leaf.txt | tr -d ' ')" != 403 || test "$(wc -l < /tmp/p7r7-s7-leaf.txt | tr -d ' ')" != 413; then
  echo "断言失败：归因两侧的唯一用例数 $(wc -l < /tmp/p7r7-added-leaf.txt) / $(wc -l < /tmp/p7r7-s7-leaf.txt)（期望 403 / 413）"; exit 1
fi
echo "DRIFT 归因 OK：新增 404 条（去重 403）全为 jpa-diagnostics 所有（agent-jvmti 的验证面在 C 侧与 build.rs，用例数 0），删除 0 条 ⇒ 无改名、无丢失"
if test "$(grep -c 'fn finish_run' poc/poc-14-diag-safety/src/agent.rs)" != 1; then echo "断言失败：finish_run 定义不唯一"; exit 1; fi
if grep -n '_jdk: &Jdk' poc/poc-14-diag-safety/src/agent.rs; then echo "断言失败：未用形参 _jdk 仍在（clippy too_many_arguments 的成因）"; exit 1; fi
if test "$(grep -c 'is_none_or' poc/poc-14-diag-safety/src/arms.rs)" != 3; then echo "断言失败：D-219 的三处 is_none_or 换形不齐（期望 3）"; exit 1; fi
echo "poc clippy 七处修复在位：finish_run 8 参、is_none_or ×3、next_back、div_ceil、collapsible_if、items_after_test_module"

# ===== Stage 8 出口复算（D-223~D-246 / PD-72~PD-80：collector-otel 的 OTLP/HTTP 接收面）=====
CO=crates/collector-otel
# 计划 §Stage 8 第 1 条：只做 OTLP/HTTP 接收——std::net::TcpListener + 独立 OS 线程 + 有界 sync_channel
if test "$(grep -c 'TcpListener::bind' $CO/src/receiver.rs)" -lt 1; then echo "断言失败：接收面没有 std::net 绑定"; exit 1; fi
if test "$(grep -c 'sync_channel' $CO/src/receiver.rs)" -lt 2; then echo "断言失败：有界队列不在位（unbounded 就是计划禁止的形状）"; exit 1; fi
if test "$(grep -cE 'std::thread::spawn|std::thread::Builder' $CO/src/receiver.rs)" != 2; then echo "断言失败：accept 线程 / 每连接线程不是 2 处"; exit 1; fi
# 硬禁边：本层不得依赖 parser-otel（只收字节不解码），也不得碰下游层
depsjpa=$(sed -n '/^\[dependencies\]/,/^\[dev-dependencies\]/p' $CO/Cargo.toml | grep -c '^jpa-')
if test "$depsjpa" != 3; then echo "断言失败：依赖表的 jpa-* 行数为 $depsjpa（期望 kernel + domain + collector-core = 3）"; exit 1; fi
if sed -n '/^\[dependencies\]/,/^\[dev-dependencies\]/p' $CO/Cargo.toml | grep -qE 'parser|storage|query|application|analysis'; then
  echo "断言失败：依赖表出现下游 crate ⇒ 「collector 不解码」破防"; exit 1
fi
echo "§Stage 8 第 1 条 OK：std::net + 有界 sync_channel + 两类线程；依赖面恰 3 个 jpa crate，无 parser/storage/query/application"
# 口径 O4（沿用 P6 O3）：零新增外部依赖——Cargo.lock 里不得出现 gRPC / HTTP 框架
if test "$(grep -cE '^name = "(tonic|prost|opentelemetry[a-z0-9-]*|hyper[a-z0-9-]*|axum[a-z0-9-]*|tower[a-z0-9-]*)"' Cargo.lock || true)" != 0; then
  echo "断言失败：Cargo.lock 出现 O4 禁词 ⇒ gRPC/HTTP 框架被引入了"; exit 1
fi
o4all=$(grep -rnE 'tonic|prost|opentelemetry|hyper|axum' $CO/src $CO/tests | wc -l | tr -d ' ')
o4code=$(grep -rnE 'tonic|prost|opentelemetry|hyper|axum' $CO/src $CO/tests | sed 's/^[^:]*:[0-9]*://' | grep -vcE '^ *[/!]' || true)
if test "$o4code" != 0; then echo "断言失败：O4 禁词在非注释行命中 $o4code（期望 0）"; exit 1; fi
grep -c '#!\[forbid(unsafe_code)\]' $CO/src/lib.rs
echo "O4 复算 OK：lock 零禁词，crate 内禁词仅出现在 $o4all 行 //! 文档（写「不得引」而不是真引了）⇒ 「不引框架」不是口头声明"
# 计划 §Stage 8 第 3 条：只监听回环 + 端口 0 起 + 实际端口回读 + 失败给 UNAVAILABLE（⇒ D-226）
grep -c 'Ipv4Addr::LOCALHOST' $CO/src/config.rs                        # 默认绑定地址是 127.0.0.1 而不是 0.0.0.0
grep -c 'local_addr()' $CO/src/receiver.rs                            # 实际端口回读
grep -c '"UNAVAILABLE"' $CO/src/receiver.rs                           # 失败态的显式标签
# 计划 §Stage 8 第 2 条：Metrics / Logs 计数显式 Unsupported（沿用 P6 D-94 的算式）
grep -c 'fn unsupported_total' $CO/src/signals.rs                     # 与 parser-otel 同名同算法
grep -c 'fn only_traces_is_marked_delivered' $CO/src/signals.rs       # 三信号里只有 Traces 被标为已交付
# 计划 §Stage 8 第 1 条的「分块传输明确拒绝」：拒在头部而不是体（先拒后读）
grep -c 'fn chunked_transfer_encoding_is_refused_by_name' $CO/src/http.rs
grep -c 'fn chunked_post_is_refused_without_producing_an_artifact' $CO/src/receiver.rs
# 计划逐条对应锚点——以下 16 条用例必须逐条存在于本轮代码（用例名不存在就是断言不存在）
for t in the_planned_default_binds_loopback_on_port_zero a_non_loopback_bind_is_refused_with_the_address_in_the_reason \
         bind_failure_carries_the_unavailable_label_and_a_kind_that_maps_to_an_exit_code \
         port_zero_binds_and_reads_back_the_actual_port binding_a_busy_fixed_port_reports_unavailable_and_is_not_silent \
         chunked_post_is_refused_without_producing_an_artifact metrics_endpoint_counts_as_unsupported_and_returns_501 \
         unsupported_total_matches_the_p6_d94_formula only_traces_is_marked_delivered an_unsupported_signal_is_counted_and_never_becomes_an_artifact \
         the_column_table_is_exactly_the_migration_table a_second_write_to_the_same_path_is_refused_not_an_overwrite \
         an_unsupported_content_type_is_415_and_says_the_two_accepted_values missing_content_length_is_411_not_400 \
         oversized_body_is_refused_before_any_body_byte_is_read conflicting_content_length_values_are_refused_as_smuggling; do
  grep -rq "fn $t" $CO/src || { echo "断言失败：§Stage 8 的锚点用例 $t 不在位"; exit 1; }
done
echo "§Stage 8 四条的 16 条锚点用例全部在位"
# §14.1 十条上限的归属划分（⇒ D-224）：十条整、四个归本层、两个自加护栏单列、六个点名交解码侧
grep -c 'pub const LIMIT_TABLE' $CO/src/config.rs
if test "$(sed -n '/pub const LIMIT_TABLE/,/^\];/p' $CO/src/config.rs | grep -c '^    (')" != 10; then
  echo "断言失败：LIMIT_TABLE 不是 10 行 ⇒ §14.1 十条被增删"; exit 1
fi
if test "$(grep -cE 'fn (owned_controls|extra_guards|deferred_limits)\(' $CO/src/config.rs)" != 3; then
  echo "断言失败：三个归属方法不满 3 个 ⇒ 4/6 划分无法自证"; exit 1
fi
# issue 码的单一出处（⇒ D-243）：27 个码常量 + 1 个目录，目录基数与常量数一致
grep -c 'pub const ISSUE_CATALOG: \[(&str, &str); 27\]' $CO/src/signals.rs
if test "$(( $(grep -c '^pub const ISSUE_' $CO/src/signals.rs) - 1 ))" != 27; then echo "断言失败：ISSUE_ 常量数与目录基数 27 不吻合"; exit 1; fi
# raw_artifact 的两处真缺陷必须仍然钉住（⇒ D-232 mode 列语义、⇒ D-233 不可覆盖）
grep -c 'MODE_UNOBSERVED: &str = ""' $CO/src/artifact.rs
grep -c 'create_new(true)' $CO/src/artifact.rs
grep -c '#\[test\]' $CO/tests/otlp_surface.rs                          # 跨 crate 对账 8 条（PD-77）
# 架构守护六处必改逐条命中新包（Stage 1 建档、Stage 8 才有实现可守）
grep -c '"jpa-collector-otel"' crates/application/tests/architecture_guard.rs
# PD-74：`#[must_use]` 不得再回到返回 Result 的 preflight 上（加了也是空断言）
if grep -B3 'fn preflight' $CO/src/receiver.rs | grep -q 'must_use'; then echo "断言失败：PD-74 的 must_use 又回到 Result 上"; exit 1; fi
echo "PD-74 OK：preflight 不再用 #[must_use] 冒充断言"
python3 - <<'PY11'  # PD-79：ArtifactKind 第六值必须同时存在 `ALL`、`scope_tag` 标签表与测试用例表三处
import re, io
ct = io.open('crates/collector-core/src/contract.rs', encoding='utf-8').read()
all_block = ct[ct.index('pub const ALL: [ArtifactKind'):]
all_block = all_block[:all_block.index('];')]
variants = re.findall(r'ArtifactKind::(\w+),', all_block)
n = int(re.search(r'pub const ALL: \[ArtifactKind; (\d+)\]', ct).group(1))
assert n == 6 and len(variants) == 6 and 'OtlpExport' in variants, (n, variants)
life = io.open('crates/collector-core/src/lifecycle.rs', encoding='utf-8').read()
tag = life[life.index('fn scope_tag'):]
tags = dict(re.findall(r'ArtifactKind::(\w+) => "([A-Z_]+)"', tag))
assert set(tags) == set(variants), ('scope_tag 漏变体', sorted(set(variants) - set(tags)))
assert tags['OtlpExport'] == 'OTLP_EXPORT' and tags['HeapDump'] == 'HEAP_DUMP', tags
cases = set(re.findall(r'CollectionScope::Artifact\(ArtifactKind::(\w+)\)', life))
assert len(cases) >= 6, ('测试表里成形的 ArtifactKind 不足', sorted(cases))
assert set(variants) <= cases, ('测试表没覆盖的变体', sorted(set(variants) - cases))
print('PD-79 OK：', n, '个变体在 ALL / scope_tag / 测试表三处同数，OtlpExport 标签为', tags['OtlpExport'])
PY11
# 计划 §Stage 8 第 4 条的缺臂逐条写入限制（不是默顺延）
grep -c '^## 19\. P7 Stage 8 处置' poc/reports/POC-13-实验报告.md
if test "$(sed -n '/^## 19\. P7 Stage 8/,/^### 附/p' poc/reports/POC-13-实验报告.md | grep -c '^| \*\*')" != 4; then
  echo "断言失败：POC-13 §19 的缺臂行不是 4 条"; exit 1
fi
# PD-80：两条 test 臂都加了 --no-fail-fast，且本轮目标数与上轮同量级（不然 DRIFT 结论无效）
for s in scripts/quality-gate.sh scripts/verify-increment.sh; do
  if test "$(grep -c 'cargo test.*--no-fail-fast' "$s")" != 2; then echo "断言失败：$s 的 test 臂加 --no-fail-fast 不为 2"; exit 1; fi
done
tg8=$(grep -c '^test result: ok' docs/reports/evidence/POST-DOCS-VERIFY-P7R8-test.log)
if test "$tg8" -lt 130; then echo "断言失败：P7R8 测试目标数 $tg8 < 130 ⇒ 运行被截断，DRIFT 结论无效（PD-80）"; exit 1; fi
echo "PD-80 OK：两侧脚本 test 臂已加 --no-fail-fast，本轮 $tg8 个目标全跑到"
# 证据件零本机路径（PD-62 同口径，在线面多了端口/PID/头部原文三类敏感项）
if grep -rn '/Users/' $CO/src $CO/tests; then echo "断言失败：collector-otel 的源与用例出现本机 home 路径"; exit 1; fi
echo "PD-62 OK：接收面代码零本机路径"
# D-245：jcmd 读线程宽限期已改判为「正确性预算」——2 s 且两条管道共用一个截止点
CJ=crates/collector-jfr/src/command.rs
if test "$(grep -c 'const READER_JOIN_GRACE: StdDuration = StdDuration::from_secs(2)' $CJ)" != 1; then
  echo "断言失败：D-245 的宽限期没有抬到 2 s"; exit 1
fi
if grep -q 'READER_JOIN_GRACE: StdDuration = StdDuration::from_millis(200)' $CJ; then echo "断言失败：旧 200 ms 常数仍在"; exit 1; fi
if test "$(grep -c 'let drain_deadline = Instant::now() + READER_JOIN_GRACE;' $CJ)" != 1; then echo "断言失败：两条管道没有共用截止点"; exit 1; fi
if test "$(grep -c '!reply.stdout.contains("未到 EOF")' $CJ)" != 1; then echo "断言失败：D-245 的反证断言不在位"; exit 1; fi
# 同源两处的 `Drop` 计数宽限期确实本轮未改（不得把“没做”读成“已收口”）
grep -c 'READER_JOIN_GRACE: StdDuration = StdDuration::from_millis(200)' crates/collector-attach/src/transport.rs crates/collector-jmx/src/transport.rs
python3 - <<'PY12'  # PD-63 同纪律：本轮新号的「登记」以文档表盘命中为准，且号段连续无空洞
import re, io
doc = io.open('docs/reports/JPA-P7-入口门禁判定与合规偏差.md', encoding='utf-8').read()
reg_d = {int(m) for m in re.findall(r'\*\*D-(\d+)\*\*', doc)}
reg_pd = {int(m) for m in re.findall(r'\*\*PD-(\d+)\*\*', doc)}
assert max(reg_d) >= 246 and max(reg_pd) >= 80, (max(reg_d), max(reg_pd))
gap_d = [n for n in range(104, max(reg_d) + 1) if n not in reg_d]
gap_pd = [n for n in range(31, max(reg_pd) + 1) if n not in reg_pd]
assert not gap_d and not gap_pd, (gap_d, gap_pd)
# Stage 8 新登记的 24 条 D + 9 条 PD 必须逐条在表盘上（只写进代码注释不算登记）
assert set(range(223, 247)) <= reg_d, sorted(set(range(223, 247)) - reg_d)
assert set(range(72, 81)) <= reg_pd, sorted(set(range(72, 81)) - reg_pd)
print('表盘 OK：D 到', max(reg_d), '/ PD 到', max(reg_pd), '且两侧无空洞')
PY12
# P7R8 增量门（docs/reports/evidence/POST-DOCS-VERIFY-P7R8.txt）：四式全绿 + DRIFT 逐条归因
# PD-80 的代价：P7R8 共跑过三轮——第一轮红项截断在 40 目标（本轮数字全部作废）、
# 第二轮 --no-fail-fast 拿到完整表盘但暴露 D-245、第三轮才是下列结论。
grep -c 'fmt=PASS clippy=PASS(rc=0) test=PASS(rc=0)' docs/reports/evidence/POST-DOCS-VERIFY-P7R8.txt   # 期望 2（主 + poc）
grep -c '证据时效=FRESH' docs/reports/evidence/POST-DOCS-VERIFY-P7R8.txt                                 # 期望 1（src_digest 首尾同值）
grep -c '测试总量：3462 passed / 138 个测试目标 / 7 ignored / 0 failed' docs/reports/evidence/POST-DOCS-VERIFY-P7R8.txt   # 主四式：3357 + 105
grep -c 'poc 测试总量：517 passed / 49 个测试目标 / 5 ignored / 0 failed' docs/reports/evidence/POST-DOCS-VERIFY-P7R8.txt # poc workspace 无回归
E8=docs/reports/evidence
added8=$(comm -13 $E8/POST-DOCS-VERIFY-P7R8-leaf-base.txt $E8/POST-DOCS-VERIFY-P7R8-leaf.txt | wc -l | tr -d ' ')
removed8=$(comm -23 $E8/POST-DOCS-VERIFY-P7R8-leaf-base.txt $E8/POST-DOCS-VERIFY-P7R8-leaf.txt | wc -l | tr -d ' ')
if test "$added8" != 105 || test "$removed8" != 0; then echo "DRIFT 条数不吻合：增 $added8（期望 105）/ 删 $removed8（期望 0）"; exit 1; fi
comm -13 $E8/POST-DOCS-VERIFY-P7R8-leaf-base.txt $E8/POST-DOCS-VERIFY-P7R8-leaf.txt | LC_ALL=C sort -u > /tmp/p7r8-added-leaf.txt
cargo test --offline -p jpa-collector-otel --all-features --all-targets -- --list 2>/dev/null | grep ': test$' | sed 's/: test$//' | awk -F'::' '{print $NF}' | LC_ALL=C sort -u > /tmp/p7r8-s8-leaf.txt
leak8=$(comm -13 /tmp/p7r8-s8-leaf.txt /tmp/p7r8-added-leaf.txt | wc -l | tr -d ' ')
if test "$leak8" != 0; then echo "DRIFT 里有不属于 collector-otel 的用例名：$(head -3 /tmp/p7r8-added-leaf.txt)"; exit 1; fi
if test "$(wc -l < /tmp/p7r8-s8-leaf.txt | tr -d ' ')" != 105; then echo "断言失败：collector-otel 唯一用例数不为 105"; exit 1; fi
echo "DRIFT 归因 OK：新增 105 条（去重 105）全为 jpa-collector-otel（lib 97 + tests/otlp_surface 8），删除 0 条 ⇒ 无改名、无丢失；D-245 只改了现有用例的断言、未增未删"

# 编号池防撞（新条目必须从 D-104 / PD-31 / R-66 / ADR-008 起）
grep -rhoE 'D-[0-9]{3}' docs | sort -u -t- -k2 -n | tail -3   # PD-68 同纪律：旧写法 `D-1[0-9][0-9]` 看不见 D-200+，表盘会假称只到 D-199
grep -rho 'PD-[0-9]\+' docs | sort -u -t- -k2 -n | tail -3
grep -rho 'R-[0-9]\+' docs/reports | sort -u -t- -k2 -n | tail -3

# E8 台账（Stage 0.3 之后必须 12 行、且新行字段数全为 14）
grep -c '^JPA-WP-P7-' docs/reports/JPA-P1-工作包台账.csv
awk -F, 'NR>73 {print NR":"NF}' docs/reports/JPA-P1-工作包台账.csv | tr '\n' ' '
```

```bash
# ===== Stage 9.1b/9.2-monitoring 出口复算（D-247~D-250 / PD-81~PD-82：monitor 组 + report/monitoring 节）=====
set -e
cd "$(git rev-parse --show-toplevel)"
# 计划 §Stage 9.1：monitor 三命令与假 bridge 必须存在且入口层不碰 collector
for t in the_three_monitor_commands_replay_the_recorded_jmx_session \
         monitor_replay_carries_points_from_multiple_mbean_families \
         monitor_series_rows_are_time_ordered \
         monitor_without_jdk_is_a_clean_error_not_a_panic \
         a_zero_pid_monitor_call_is_a_usage_error \
         every_monitor_brief_puts_the_three_disclaimers_before_any_count \
         report_monitoring_json_is_a_single_monitor_report_document \
         report_monitoring_markdown_leads_with_the_three_disclaimers; do
  grep -rq "fn $t" crates/app-cli/tests/online.rs || { echo "断言失败：§Stage 9 monitor/report 黑盒用例 $t 不在位"; exit 1; }
done
echo "§Stage 9 monitor+report 8 条黑盒锚点全部在位"
# D-247：report/monitoring.rs 三构造器 + kind 常量必须存在
grep -q 'pub const fn sample' crates/application/src/report/monitoring.rs || { echo "缺 MonitorReport::sample"; exit 1; }
grep -q 'pub const fn watch' crates/application/src/report/monitoring.rs || { echo "缺 MonitorReport::watch"; exit 1; }
grep -q 'pub const fn series' crates/application/src/report/monitoring.rs || { echo "缺 MonitorReport::series"; exit 1; }
grep -q 'jpa-monitor-report' crates/application/src/report/monitoring.rs || { echo "缺 kind 常量"; exit 1; }
grep -q 'ReportCommand::Monitoring' crates/app-cli/src/main.rs || { echo "report.monitoring 未接入 CLI"; exit 1; }
echo "D-247 OK：MonitorReport 三构造器 + kind + ReportCommand::Monitoring 均在位"
# D-250：replay 臂必须动态化 Uptime（否则 §7.6 身份复核退 4）
grep -q 'java.lang:type=Runtime' crates/application/src/monitor_service.rs || { echo "缺 D-250 的 Runtime Uptime 动态化"; exit 1; }
grep -q 'now_ms.saturating_sub(started_at_ms)' crates/application/src/monitor_service.rs || { echo "Uptime 未按 now-started_at 动态化"; exit 1; }
echo "D-250 OK：replay_factory 动态改写 Runtime#Uptime"
# 架构纪律：application 是唯一组合根，app-cli 不得直接 use 任何 collector
grep -RE 'use jpa_collector' crates/app-cli/src/main.rs && { echo "断言失败：app-cli 直接 use collector（违反 §Stage 9.1 组合根纪律）"; exit 1; } || echo "组合根纪律 OK：app-cli 不直接 use collector"
# PD-62/PD-81 同纪律：三件入库文档零本机绝对路径（用 $HOME 针，避免与本检查行自撞）
if grep -rn "$HOME" docs/reports/JPA-P7-入口门禁判定与合规偏差.md; then echo "断言失败：本文件含本机主目录路径"; exit 1; fi
echo "脱敏 OK：本文件不含 \$HOME"
# 编号池推进（本轮新增 D-247~D-250 / PD-81~PD-82）
last_d=$(grep -rhoE 'D-[0-9]{3}' docs | sort -u -t- -k2 -n | tail -1)
last_pd=$(grep -rhoE 'PD-[0-9]+' docs | sort -u -t- -k2 -n | tail -1)
echo "编号表盘：D 末 = $last_d（至少 D-250），PD 末 = $last_pd（至少 PD-82）"
# PD-68 同纪律：本阶段后续还会推号，故用「至少推进到」而非相等（否则下一切片一加号本轮就假红）
# `test` 无字符串 `>=` 运算符，先削去前缀取数值再用 `-ge`（否则 `>=` 会被当非法操作符报错）
test "${last_d#D-}" -ge 250 || { echo "D 表盘未推进到 D-250"; exit 1; }
test "${last_pd#PD-}" -ge 82 || { echo "PD 表盘未推进到 PD-82"; exit 1; }
echo "Stage 9.1b/9.2-monitoring 出口复算整块 rc=0"
```

```bash
# ===== Stage 9.1c/9.2-diagnostics 出口复算（D-251~D-253 / PD-83：diagnose 六命令 + report/diagnostics 节）=====
set -e
cd "$(git rev-parse --show-toplevel)"
# 计划 §Stage 9.1：diagnose 六命令黑盒必须存在且 CI 无 JDK 全绿
for t in all_six_diagnose_commands_are_reachable_and_refused_without_jdk \
         an_unauthorized_diagnose_exits_nonzero_and_prints_an_audit_ref \
         an_over_budget_diagnose_refuses_at_resource_budget \
         a_zero_pid_diagnose_is_a_usage_error_not_a_gate_run \
         report_diagnostics_json_envelope_is_well_formed \
         report_diagnostics_markdown_leads_with_the_three_disclaimers \
         every_diagnose_brief_puts_the_three_disclaimers_before_the_gate_line; do
  grep -rq "fn $t" crates/app-cli/tests/online.rs || { echo "断言失败：§Stage 9.1c 黑盒用例 $t 不在位"; exit 1; }
done
echo "§Stage 9.1c diagnose 7 条黑盒锚点全部在位"
# 组合根：六命令 × 能力/影响映射 + 默认拒绝闸门必须在位
grep -q 'pub enum DiagnosticOperation' crates/application/src/diagnostic_service.rs || { echo "缺 DiagnosticOperation 六值枚举"; exit 1; }
test "$(grep -c 'DiagnosticOperation::' crates/application/src/diagnostic_service.rs | head -1)" -gt 0 || { echo "六命令未建模"; exit 1; }
grep -q 'SafetyGate::new' crates/application/src/diagnostic_service.rs || { echo "未复用 Stage 7 的 SafetyGate"; exit 1; }
grep -q 'DenyAllAuthorization' crates/application/src/diagnostic_service.rs || { echo "缺 D-251 默认拒绝授权"; exit 1; }
echo "D-251 OK：diagnose 复用 SafetyGate + DenyAllAuthorization 默认拒绝"
# D-253：cancel/jfr-stop 的能力映射显式写死（非兜底）
grep -q 'DiagnosticOperation::Cancel => Capability::AttachToJvm' crates/application/src/diagnostic_service.rs || { echo "缺 D-253 cancel→AttachToJvm 映射"; exit 1; }
echo "D-253 OK：cancel→AttachToJvm 显式映射在位"
# report/diagnostics.rs：kind 常量 + 三构造入口 + 三免责段前置
grep -q 'jpa-diagnostic-report' crates/application/src/report/diagnostics.rs || { echo "缺 DiagnosticReport kind"; exit 1; }
grep -q 'ReportCommand::Diagnostics' crates/app-cli/src/main.rs || { echo "report.diagnostics 未接入 CLI"; exit 1; }
grep -q 'Command::Diagnose' crates/app-cli/src/main.rs || { echo "diagnose 六命令未接入 CLI"; exit 1; }
echo "report/diagnostics 节与 CLI 入口均在位"
# 架构纪律：application 是唯一组合根，app-cli 不得直接 use jpa_diagnostics
grep -RE 'use jpa_diagnostics' crates/app-cli/src/main.rs && { echo "断言失败：app-cli 直接 use diagnostics（违反 §Stage 9.1 组合根纪律）"; exit 1; } || echo "组合根纪律 OK：app-cli 不直接 use diagnostics"
# 脱敏：本文件不含本机主目录
if grep -rn "$HOME" docs/reports/JPA-P7-入口门禁判定与合规偏差.md; then echo "断言失败：本文件含本机主目录路径"; exit 1; fi
echo "脱敏 OK：本文件不含 \$HOME"
# 编号池推进（本轮新增 D-251~D-253 / PD-83）；用 -ge 避免下一切片推号假红
last_d=$(grep -rhoE 'D-[0-9]{3}' docs | sort -u -t- -k2 -n | tail -1)
last_pd=$(grep -rhoE 'PD-[0-9]+' docs | sort -u -t- -k2 -n | tail -1)
echo "编号表盘：D 末 = $last_d（至少 D-253），PD 末 = $last_pd（至少 PD-83）"
test "${last_d#D-}" -ge 253 || { echo "D 表盘未推进到 D-253"; exit 1; }
test "${last_pd#PD-}" -ge 83 || { echo "PD 表盘未推进到 PD-83"; exit 1; }
echo "Stage 9.1c/9.2-diagnostics 出口复算整块 rc=0"
```

```bash
# ===== Stage 9.3 POC-18 出口复算（D-254~D-255 / PD-84：跨平台编译面矩阵）=====
set -e
# 1) 等价脚本与报告均在位
test -f poc/poc-18-cross-platform/run-matrix.sh || { echo "缺 POC-18 矩阵脚本"; exit 1; }
test -f poc/reports/POC-18-实验报告.md || { echo "缺 POC-18 报告"; exit 1; }
test -f poc/reports/data/poc-18/matrix.log || { echo "缺 matrix.log（未实跑）"; exit 1; }
echo "POC-18 件齐：脚本 + 报告 + matrix.log"
# 2) 脚本顶带 exec </dev/null + LC_ALL=C（BSD grep / zsh 展开纪律）
grep -q 'exec < /dev/null' poc/poc-18-cross-platform/run-matrix.sh || { echo "脚本缺 exec </dev/null"; exit 1; }
grep -q 'export LC_ALL=C' poc/poc-18-cross-platform/run-matrix.sh || { echo "脚本缺 LC_ALL=C"; exit 1; }
echo "脚本纪律 OK：exec </dev/null + LC_ALL=C"
# 3) 两条 macOS 臂必须 CHECK-PASS
test "$(grep -c '^RESULT aarch64-apple-darwin = CHECK-PASS' poc/reports/data/poc-18/matrix.log)" -ge 1 || { echo "aarch64 臂未 PASS"; exit 1; }
test "$(grep -c '^RESULT x86_64-apple-darwin = CHECK-PASS' poc/reports/data/poc-18/matrix.log)" -ge 1 || { echo "x86_64-apple 臂未 PASS"; exit 1; }
echo "macOS 两臂编译面 PASS"
# 4) Windows 不得记 PASS（只允许 BLOCKED/FAIL）；两个 Linux 臂必须 UNVERIFIED，不得被读成通过
if grep -E '^RESULT x86_64-pc-windows-msvc = CHECK-PASS' poc/reports/data/poc-18/matrix.log; then echo "断言失败：Windows 臂被记成 PASS（本机无 MSVC 工具链）"; exit 1; fi
grep -E '^RESULT x86_64-pc-windows-msvc = CHECK-' poc/reports/data/poc-18/matrix.log >/dev/null && echo "Windows 臂非 PASS（BLOCKED/FAIL OK）"
for lt in x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu; do
  if grep -E "^RESULT $lt = CHECK-PASS" poc/reports/data/poc-18/matrix.log; then echo "断言失败：Linux 臂 $lt 被记成 PASS"; exit 1; fi
  grep -E "^RESULT $lt = UNVERIFIED" poc/reports/data/poc-18/matrix.log >/dev/null || { echo "Linux 臂 $lt 未记 UNVERIFIED"; exit 1; }
done
echo "Linux 两臂均记 UNVERIFIED（未安装故未验证）"
# 5) JVM 兼容矩阵：11/17/25 在报告中明标未验证
grep -q '未验证' poc/reports/POC-18-实验报告.md || { echo "POC-18 报告缺 11/17/25 未验证披露"; exit 1; }
echo "JVM 兼容矩阵 11/17/25 未验证已披露"
# 6) 编号池推进（本轮新增 D-254~D-255 / PD-84）；用 -ge 避免下一切片推号假红
last_d=$(grep -rhoE 'D-[0-9]{3}' docs | sort -u -t- -k2 -n | tail -1)
last_pd=$(grep -rhoE 'PD-[0-9]+' docs | sort -u -t- -k2 -n | tail -1)
echo "编号表盘：D 末 = $last_d（至少 D-255），PD 末 = $last_pd（至少 PD-84）"
test "${last_d#D-}" -ge 255 || { echo "D 表盘未推进到 D-255"; exit 1; }
test "${last_pd#PD-}" -ge 84 || { echo "PD 表盘未推进到 PD-84"; exit 1; }
echo "Stage 9.3 POC-18 出口复算整块 rc=0"
```

```bash
# ===== Stage 9.6~9.9 收口复算（交付清单 / §3.8 追溯 / 台账 ACCEPTED / 权威门禁轮 / P7R9 增量 / 终审计）=====
# 本块全部对**已归档证据件**做 grep 复算，不重跑 cargo / JVM / 门禁（读者可离线复现）。
set -e
cd "$(git rev-parse --show-toplevel)"
GATE=docs/reports/evidence/20261205T044450Z
# 1) 固定四式回权威门禁轮归档复算（主 3493/139/7/0，poc 517/49/5/0）
m_pass=$(grep -cE '^test [^ ].* ok$' "$GATE/04-test.log")
m_fail=$(grep -cE '^test [^ ].* FAILED$' "$GATE/04-test.log" || true)
m_tgt=$(grep -c '^test result: ok' "$GATE/04-test.log")
m_ign=$(awk '/^test result: ok\./{s+=$8} END{print s+0}' "$GATE/04-test.log")
test "$m_pass" = 3493 -a "$m_tgt" = 139 -a "$m_ign" = 7 -a "$m_fail" = 0 || { echo "主四式漂移：$m_pass/$m_tgt/$m_ign/$m_fail"; exit 1; }
p_pass=$(grep -cE '^test [^ ].* ok$' "$GATE/08-poc-test.log")
p_fail=$(grep -cE '^test [^ ].* FAILED$' "$GATE/08-poc-test.log" || true)
p_tgt=$(grep -c '^test result: ok' "$GATE/08-poc-test.log")
p_ign=$(awk '/^test result: ok\./{s+=$8} END{print s+0}' "$GATE/08-poc-test.log")
test "$p_pass" = 517 -a "$p_tgt" = 49 -a "$p_ign" = 5 -a "$p_fail" = 0 || { echo "poc 四式漂移：$p_pass/$p_tgt/$p_ign/$p_fail"; exit 1; }
echo "四式 OK：主 3493/139/7/0 · poc 517/49/5/0"
# 2) 权威门禁轮 37 步 = 29 纯 PASS + 8 CONDITIONAL，零坏步，结论=PASS / FRESH / src_digest 一致
g_all=$(grep -cE '^[0-9]{2}[a-z]?-[a-z0-9-]+=' "$GATE/summary.txt")
g_cond=$(grep -cE '=PASS\(CONDITIONAL\)$' "$GATE/summary.txt")
g_bad=$(grep -cE '=(FAIL|SKIPPED|DEFERRED|ERROR)$' "$GATE/summary.txt" || true)
test "$g_all" = 37 -a "$g_cond" = 8 -a "$g_bad" = 0 -a "$((g_all - g_cond))" = 29 || { echo "门禁步漂移：总=$g_all 条件=$g_cond 坏=$g_bad"; exit 1; }
grep -q '^结论=PASS$' "$GATE/summary.txt" && grep -q '^证据时效=FRESH$' "$GATE/summary.txt" && grep -q '^src_digest=cf56fedfbc16aad7$' "$GATE/summary.txt" || { echo "门禁结论/时效/digest 不符"; exit 1; }
echo "门禁 OK：37=29+8 · 0 坏步 · PASS/FRESH/cf56fedfbc16aad7"
# 3) P7R9 增量：FRESH + EQUIVALENT + digest 两端等于门禁轮（对汇总件 grep，不重跑）
I=docs/reports/evidence/POST-DOCS-VERIFY-P7R9.txt
test -f "$I" || { echo "缺 P7R9 增量汇总件"; exit 1; }
grep -q '证据时效=FRESH' "$I" && grep -q '集合等价判定=EQUIVALENT' "$I" || { echo "P7R9 非 FRESH/EQUIVALENT"; exit 1; }
grep -q 'src_digest_start=cf56fedfbc16aad7' "$I" && grep -q 'src_digest_end=cf56fedfbc16aad7' "$I" || { echo "P7R9 digest 两端与门禁轮不一致"; exit 1; }
echo "P7R9 OK：FRESH + EQUIVALENT + digest 两端 cf56fedfbc16aad7"
# 4) 终审计件 FAIL=0（Stage 9.8）
A=docs/reports/evidence/POST-DOCS-VERIFY-P7R9-final-audit.txt
test -f "$A" || { echo "缺终审计件"; exit 1; }
fa=$(grep -c '^FAIL' "$A" || true)
test "$fa" = 0 || { echo "终审计 $fa 条 FAIL"; exit 1; }
grep -q '^PASS=76 FAIL=0$' "$A" || { echo "终审计汇总行非 76/0"; exit 1; }
echo "终审计 OK：76 PASS / 0 FAIL"
# 5) 交付清单 + §3.8 + 台账 12 ACCEPTED + 风险表 R-66~R-73
test -f docs/reports/JPA-P7-首轮交付物清单.md || { echo "缺交付清单"; exit 1; }
grep -q '^### 3.8' docs/reports/JPA-P0-003-追溯矩阵.md || { echo "追溯矩阵 §3.8 未开"; exit 1; }
acc=$(grep -E '^JPA-WP-P7-' docs/reports/JPA-P1-工作包台账.csv | grep -cE ',(DONE|ACCEPTED)')
test "$acc" = 12 || { echo "台账 WP-P7 ACCEPTED 非 12（实测 $acc）"; exit 1; }
rr=$(grep -cE '^\| R-(6[6-9]|7[0-3]) ' docs/reports/JPA-P0-技术风险登记表.md)
test "$rr" = 8 || { echo "风险表 R-66~R-73 非 8 行（实测 $rr）"; exit 1; }
echo "文档面 OK：清单在位 + §3.8 已开 + 台账 12 ACCEPTED + 风险表八行"
# 6) POC-18 编译面四态（非 macOS 臂一律不得记成 PASS）
M=poc/reports/data/poc-18/matrix.log
grep -q '^RESULT aarch64-apple-darwin = CHECK-PASS' "$M" && grep -q '^RESULT x86_64-apple-darwin = CHECK-PASS' "$M" || { echo "macOS 臂未 CHECK-PASS"; exit 1; }
grep -q '^RESULT x86_64-pc-windows-msvc = CHECK-BLOCKED' "$M" || { echo "Windows 未记 BLOCKED"; exit 1; }
if grep -qE '^RESULT (x86_64-pc-windows-msvc|x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu) = CHECK-PASS' "$M"; then echo "非 macOS 臂被记成 PASS"; exit 1; fi
for lt in x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu; do grep -q "^RESULT $lt = UNVERIFIED" "$M" || { echo "$lt 未记 UNVERIFIED"; exit 1; }; done
echo "POC-18 四态 OK：macOS×2 PASS / Windows BLOCKED / Linux×2 UNVERIFIED"
# 7) fuzz 七目标 + 基线文档
test "$(ls fuzz/fuzz_targets/*.rs | wc -l | tr -d ' ')" = 7 || { echo "fuzz 目标非 7"; exit 1; }
test -f docs/reports/fuzz/P7-Fuzz-基线.md || { echo "缺 P7-Fuzz-基线.md"; exit 1; }
echo "fuzz OK：七目标 + 基线文档在位"
# 8) 明确不做（不得被读成已做）
test "$(grep -m1 '^version' Cargo.toml | tr -d '\"' | awk '{print $3}')" = 0.5.0 || { echo "版本被 bump（O1）"; exit 1; }
nav=$(sed -n '/pub enum View/,/^}/p' crates/app-desktop/src/nav.rs | grep -cE '^\s+(Overview|Tasks|Settings),')
test "$nav" = 3 || { echo "nav View 非三项（O2 冻结被翻转）"; exit 1; }
echo "冻结 OK：版本 0.5.0 + nav View 仍三项"
# 9) 编号池推进 + 脱敏（针用 $HOME 而非字面 /Users/，避免与本块自撞）
last_d=$(grep -rhoE 'D-[0-9]{3}' docs | sort -u -t- -k2 -n | tail -1)
last_pd=$(grep -rhoE 'PD-[0-9]+' docs | sort -u -t- -k2 -n | tail -1)
test "${last_d#D-}" -ge 255 || { echo "D 表盘 < D-255"; exit 1; }
test "${last_pd#PD-}" -ge 84 || { echo "PD 表盘 < PD-84"; exit 1; }
echo "编号表盘：D 末 = $last_d, PD 末 = $last_pd"
if grep -rln "$HOME" docs/reports/JPA-P7-入口门禁判定与合规偏差.md docs/reports/JPA-P7-首轮交付物清单.md docs/reports/JPA-P0-003-追溯矩阵.md; then echo "入库文档含本机主目录（脱敏破口）"; exit 1; fi
echo "脱敏 OK：三件入库文档不含 \$HOME"
echo "Stage 9.6~9.9 收口复算整块 rc=0"
```
