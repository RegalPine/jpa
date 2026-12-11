# JPA-P6 入口门禁判定与合规偏差

依据 `JPA-09-005` §4.7（P6 目标 / 入口条件 / 出口条件）与计划 `P6_线程锁与调用链分析`（M6 / 库能力全交付，版本停 0.5.0）；工作包定义 `JPA-09-002` §11（`JPA-WP-P6-001~012`）；PoC 判据 `JPA-09-004` §14 / §15；证据闸门 `JPA-09-002` §16.2 / §16.3。本文件是 **P6 的入口证据与四条关键裁定的唯一落盘处**：新偏差自 **D-91** 起、纪律偏差自 **PD-20** 起、新风险自 **R-56** 起（既有**已用序号**为 D-90 / PD-19 / R-55，出处 `JPA-P5-首轮交付物清单.md` §5/§7；风险主表当时只到 R-45，缺的 R-46~R-55 十行已按 **PD-22** 补齐，现表内最大值 **R-62**）。出口证据与易变数住在 `JPA-P6-首轮交付物清单.md`（Stage 6.5 产出）。

---

## 0. 关键裁定（O1~O4，本节是四条口径的唯一落盘处）

P6 的入口条件在 `JPA-09-005 §4.7` 与计划 Summary 之间有四处字面冲突。按 `JPA-09-005 §3` 原则 1「先闭环再扩展」与原则 6「每阶段可发布」，裁定如下，后续 Stage 不得 reinterpret：

| # | 口径 | 裁定内容 | 冲突面与登记 |
|---|---|---|---|
| **O1** | **版本与可见性冻结** | `[workspace.package] version` 保持 **`0.5.0`**（`Cargo.toml:13` 即证据）：不 bump 1.3.0、不宣布 1.0.0。`app-desktop` 的 `nav.rs` `View` 仍只 `{Overview, Tasks, Settings}` 三项，CPU / Memory / GC / Thread / Trace 保持 `Reserved`。§4.7 DoD 的「统一关联工作区」与「§2.2 宽口径补齐声明」**不在本轮交付** | 与 P4 D-61 / P5 §1.1 裁定 C 同构 ⇒ **D-91**。**解锁条件（唯一）**：M3 收口轮宣布 1.0.0 后同轮执行 bump + nav 翻转，两者不得只做其一 |
| **O2** | **遗留包并入 010+011** | `WP-P3-010`（线程等待关系 + 锁拥有关系模型）与 `WP-P3-011`（死锁候选检测）随 Stage 4 的 `analysis-thread` 建档一并落地，台账补账两行；`WP-P3-008`（基础 GC 分析）**不并**，仍挂 P5 可见性轮 | 依据：`JPA-P0-003-追溯矩阵.md` 与 P4 清单 §129「线程关系/死锁七个 P3 遗留 WP 仍属下一轮」；008 与线程锁无底座关系，并入会把 GC 可见性轮的工作搬空 ⇒ 无偏差，属计划内补交 |
| **O3** | **OTLP 自研解码，零新增外部依赖** | 手写 protobuf wire reader + proto3 JSON 映射：**不引 `prost`、不引 `opentelemetry-proto`、不产 `build.rs` / 不依赖 `protoc`**。与仓库既有做法同构（JFR / HPROF 皆自研解码） | 偏离 `JPA-03-009 §18.2`「建议用 Protobuf 代码生成」⇒ **D-93**，走规范回写（Stage 6.6 周边件同步）。POC-12 已实测该路径可行（四臂逐数一致 + 语义锚点，见 §3.1；但首轮实证「不带 schema 的对照」接不住字段号错位 ⇒ PD-24） |
| **O4** | **不建 `collector-otel`** | §4.7 字面要求 P6 建 `collector-otel`（仅离线接入），但 `JPA-09-003 §14` 把全部 `collector-*` 排在 **P7**，且 §4.4.6 的职责「OTLP 数据接入 / Trace 数据接收 / 外部观测数据适配」是**在线语义**。**裁定：离线 OTLP 文件接入归 `parser-otel` + `data-format` 组合根**，`collector-otel` 随 P7 在线门禁建档 | §4.7 的字面偏离 ⇒ **D-92**（处理方式与 P5 D-79 对 `analysis-gc` 的偏离完全同构） |

**四条裁定的共同后果**：P6 的交付面是「**库能力 + 离线接入**」，不是「产品可见的线程锁 Trace 分析页」。任何把 P6 读成「用户已能看到 Trace 树 / 死锁视图」的表述都是越界（⇒ §5 D-91 / D-94）。

---

## 1. 入口条件逐条判定（含 M4 + M5 达成度核对）

### 1.1 M4 / M5 达成度核对（入口前提，不重述交付细节）

| 里程碑 | 判定 | 对本轮的约束 |
|---|---|---|
| **M4**（P4 / CPU 与方法分析） | **PASS_WITH_LIMITATIONS**（`JPA-P4-首轮交付物清单.md` §4.1）：十二包 ACCEPTED、门禁 24 步中 23 PASS + 1 SKIPPED、时效 FRESH；**DoD-1 与 DoD-4 判未达成**并已量化 | P4 未达成项（并行分片不变性、真实数据方法归因）**不由 P6 顺带宣布关闭**；P6 沿用 O6「单线程确定序」口径 |
| **M5**（P5 / 内存与 GC 深度分析） | **PASS_WITH_LIMITATIONS，版本停 0.5.0**（`JPA-P5-首轮交付物清单.md` §4.1）：库能力全链交付、28 步权威门禁 PASS；限制四条 = B 臂回读未实装（D-87）/ 产品侧规模基准未落地（D-90）/ golden 三处口径差未闭合（R-53）/ CLI 可见而 GUI 不可读（R-55） | 同上：M5 的四条限制**原样保留**，P6 不吸收、不宣布解除。`R-55` 的解锁条件与本轮 O1 是同一个（M3 收口轮），故 P6 结束后该风险的语义变成「四个面（CPU/Memory/GC/Thread+Trace）CLI 可见、Desktop 全不可见」 |
| 入口条件本身 | `JPA-09-005 §4.7` 的入口项（M5 收口 + POC-11 / POC-12 就绪 + 规范 GAP-1 不阻断）**全部满足**；其中「规范 GAP-1 不阻断」是**本轮现场解除的**（§2），不是入口既有事实 | P5 清单 §4.2 明列五项「属下一轮，不得被读成本轮已完成」，其中第 5 项（真实泄漏案例与跨域真实数据）在 P6 只推进到「跨域关联有 POC-12 实测夹具」，**不宣称真实业务数据**（⇒ D-96） |

**结论**：M4 / M5 是**有条件达成**，P6 的入口合法（`JPA-09-005 §2.1` 允限通过），但 P6 的成果不得被用来反推 M4 / M5 未达成项已闭合——这是 P5 入口文档裁定 §1 的失效条件，本轮原样适用。

### 1.2 P6 四个入口封锁点判定

| # | 封锁点 | 入口现场事实 | Stage 0 判定 | 证据 |
|---|---|---|---|---|
| ① | **GAP-1**：`JPA-04-007` 正文是 `JPA-04-006` 的逐字节副本 | 原 1835 行相同、文件头自述「文档编号：JPA-04-006」；`JPA-P0-001` F-01 / GAP-1 | **已解除**（2026-12-03，Stage 0.1） | §2 逐条 |
| ② | **RTM §4 第 3 条硬门禁**：GAP-1 补齐前 WP-P6-004~006 保持 BACKLOG | `JPA-P0-003-追溯矩阵.md:224` | **已解除**，原文保留供历史引用；WP-P6-004 / 005 / 006 转 **READY** | 矩阵 `:39` 标记解除 + `:224` 改写；风险表 **R-12** 转「部分闭环」 |
| ③ | **POC-12 从未执行** | `poc/reports/` 只有 01~11、15；`poc/` 无 poc-12 | **已解除**：POC-12 实跑并判 **PASS_WITH_LIMITATIONS**（退出码 2，门禁计通过） | §3.1 + `poc/reports/POC-12-实验报告.md` §15 |
| ④ | **POC-11 §14.3 只验身份不混淆**，三项语义明写留 P6 | `POC-11-实验报告.md:53/231`（§12 限制 6） | **已解除**：三项补验落地，补章 **§17**，V1~V5 **5/5 PASS** | §3.2 + `POC-11-实验报告.md` §17 |
| ⑤ | **`analysis-thread` 从未建档**，WP-P3-010/011 从未落地 | `crates/` 24 个无 thread/lock/trace 分析包；台账无 010/011 行 | **不属于入口封锁，属本轮交付内容**：按 O2 并入 Stage 4，Stage 1 先建 crate 壳 | `Cargo.toml` members 24 → 28（Stage 1 后复验） |

**入口门判定：通过。** 四条封锁点全部解除，可进入 Stage 1。判定所依赖的每条数字都能用 §9 的命令复算。

---

## 2. GAP-1 补齐判定（封锁点 ①②）

### 2.1 机械可检面（F-01 的原始判据）

F-01 的登记语是「`diff` 两文件输出 SAME；文件头自述『文档编号：JPA-04-006』」。逐项复验：

| 判据 | 补齐前 | 补齐后（实测） |
|---|---|---|
| `diff docs/JPA-04-006….md docs/JPA-04-007….md` | SAME（1834 行相同） | **不同**（04-007 = 815 行，04-006 未改动） |
| 文件头「文档编号」 | `JPA-04-006` | **`JPA-04-007`**，且「文档名称」为线程与锁分析规范 |
| 章节骨架 | 抄自 04-006（GC 词汇） | 26 节，节序照 `JPA-04-009 Trace 关联分析规范` 建 |
| 语义锚点 | 无 | 逐节回指 `JPA-02-006 §12/§13/§14/§15/§16`，业务侧回指 `JPA-01-006` |
| Rust 类型名一致性 | 不适用 | 与 `JPA-02-006 §19.1/§19.5/§19.6/§19.7` 逐字一致（`LockId` / `Lock` / `LockType` 九值 / `ContentionId` / `LockContention` / 七条类型约束）——Stage 2 直接按此建档 |

周边件同步（三处，均已落）：`JPA-P0-001:91` GAP-1 状态转「已补齐（2026-12-03，P6 Stage 0.1）」、`JPA-P0-003:39` 的 `**规范缺项 GAP-1**` 标记解除、`JPA-P0-003:224` §4 第 3 条改写为「门禁已解除（时点 2026-12-03…）」并保留原文、`JPA-P0-技术风险登记表.md` R-12 转「**部分闭环**」（仍开的半边是 GAP-2 `JPA-07-009`，本轮不涉，故整行**不宣布闭环**）。

### 2.2 定稿面 vs 占位面（诚实切分）

计划 0.1 要求「本轮必须定稿的最小集」七项，「可视化 / 存储映射 / 版本演进」三节允许占位但必须写明归属轮次与依据。实测：

- **已定稿（不得被读成占位）**：§2 分析范围与边界、§4 领域模型、§8 锁事件标准化（Monitor / AQS / Synchronizer 三源）、§9 锁竞争分析（含 §9.1 四口径）、§10 等待图与锁依赖图、§11 死锁候选检测（含 §11.3 结论分级）、§15 数据质量与异常处理、§22 测试与验收。
- **占位且已声明归属**：§17 存储设计（**三张表的表结构已定稿**：`lock_event` / `lock_contention` / `thread_lifecycle_event`，列清单取 `JPA-02-006 §20`；**索引与保留策略**留存储收口轮）、§20 可视化规范（五条已冻结的呈现约束写了，页面归属产品可见性轮）、§23 版本演进（对外版本号属清单 §1.1 裁定，本轮停 0.5.0）。
- **未省项核对**：计划风险表第 1 行的硬约束「死锁与锁竞争语义章节不得省」→ §9 / §10 / §11 三节共 141 行实质条款，含「单次 Thread Dump 只出死锁候选、不断言长期阻塞」的语义约束（§11.2）。⇒ **无偏差**；三节占位本身是 O1 的直接后果 ⇒ **D-95**。

### 2.3 WP-P6-004~006 转 READY 的条件

RTM §4 第 3 条解除后，三包进 READY 还需要 §3 的 POC 判据：

| WP | 规范条款已定稿 | POC 依据已就位 | 判定 |
|---|---|---|---|
| WP-P6-004 锁事件归一 | §8（三源归一 + ABSENT 语义） | POC-12 §15.3 第 10 项（41 / 12 / 419 事件 + `jcmd` 对照件 0 段） | **READY** |
| WP-P6-005 锁竞争度量 | §9（四口径 + 下界语义） | POC-12 S4（115 正确 / 0 误归属 / 3 漏关联，分母 472 闭合） | **READY** |
| WP-P6-006 锁依赖图 | §10（同一 `WaitForGraph` 的两种投影） | POC-11 §14.2 第 3 条（3 环逐跳证据，11/11 与 JVM 一致）+ POC-12 ownable 对照 | **READY** |

---

## 3. POC-12 判定表与 POC-11 补验判定表（封锁点 ③④）

### 3.1 POC-12：OTLP 离线接入 + Trace 跨源关联（`JPA-09-004 §15`）

**结论 PASS_WITH_LIMITATIONS，退出码 2**（门禁计通过，不写成 PASS）。硬条件全部为实测：

| 判据 | 要求 | 实测 |
|---|---|---|
| §15.4 六策略误归属合计 | **必须 0** | **0**（S1 84/0/0、S2 97/0/83、S3 12/0/174、S4 115/0/3、S5 16/0/3、S6 18/0/0），每行分母闭合式见报告 §8.2 |
| 六策略中「正确 = 0」的策略数 | 0（>0 即该策略在本夹具上不可评估） | **0** |
| §15.5 五通过条件未达数 | 0 | **0**（C1 观测 150 / 推断 6 / 未关联 0；C2 242 组重叠 → 0 条边；C3 6 组池复用负样本 → 0 条跨请求误归属；C4 114 个异步标记 Span 里 108 个可上溯到根；C5 悬空父 6 → 补齐 0 / 合成根 0） |
| 解码面交叉 | 独立实现对照 | **四臂逐数一致**（180 Span / 722 未知字段 / digest `4cad6d4a85118f4a` 四处全等：Rust 自研 × `protoc --decode_raw` × Python 独立解码器 × 夹具侧 `otlp-census.py`），并带 `spans_with_attrs=180` **语义**锚点。首轮的三臂口径曾全绿却漏掉 Span 字段号错位 ⇒ **PD-24 / D-98** |
| 两编码一致性 | JSON ≡ Protobuf | Span 集合一致 **true**、TraceId 集合一致 **true** |
| 构造面反证（防「空跑蒙过」） | 每条通过条件都要能翻红 | **11/11 PASS**（`selftest` 不读夹具，rc=0，探针串 `POC-12 构造面自测表 汇总` 已入日志） |
| 畸形输入 | 不得 panic | **0 panic**（四例逐条给 `Err` 内容） |
| 自动化断言 | — | **19 passed / 0 failed** |
| 资源 | — | `run` 0.46 s / 峰值 RSS 14.8 MiB；`selftest` 0.34 s / 3.1 MiB |

**限制 8 条**（全部指回一个实测零值或缺段，逐条见报告 §12）：S2 漏关联 36、S3 漏关联 174（夹具性质，`com.acme.*` 不在 JFR 栈里）、S4 漏关联 2、S5 漏关联 3、`jdk.ThreadUnpark` 实测 **0 事件**、未知字段只在 Protobuf 臂出现（pb 722 / json 0）、`jcmd Thread.print` 两份快照 ownable 段均 **0**（必须读 ABSENT）、OTLP 由自产导出器生成（⇒ **D-96**）。

**对 Stage 3/5 的直接约束**（报告 §16 D1~D10 的落点）：`parser-otel` 五模块建档不拆 crate；未知字段逐层计数并暴露 `unknown_field_count`（本轮定稿口径：计划字面的 `unsupported_field_count` 在实现里分成三个名——字段级 `unknown_field_count`、`AnyValue` 分支级 `unsupported_value_count`、枚举级 `unsupported_kind_spans` ⇒ P6 清单 **D-101**）；未识别枚举一律 `Unknown` 禁止回落零值（本轮真实修掉的缺陷）；时间窗口容差固定 **0** 且「同线程」是硬前置；关联三元组复用 `kernel::{Confidence, ConfidenceLevel}`（唯一定义地 `crates/kernel/src/confidence.rs`） + `domain::relation::CorrelationMetadata`（三元组载体，`crates/domain/src/relation.rs:359`）（计划字面写「复用 `query::correlation`」，但三个 analysis 包禁依赖 `query`，照字面做会踩 Stage 1 依赖表 ⇒ P6 清单 **D-102**）。

### 3.2 POC-11 §14.3 的 P6 三项补验（封锁点 ④）

**结论：补验 5/5 PASS，POC-11 整体仍判 PASS 且 §14.4 五条判定与 P5 归档轮逐字未变**（`diff` 只有一条 limitation 文案变化，原轮判定不改）。补章写在 `POC-11-实验报告.md` **§17**（9 小节）。

| 门槛 | 内容 | 实测 |
|---|---|---|
| **V1** | 快照自带 `threadDump.time` 且严格递增（定序依据不是文件名） | 4 份快照全部带时间，`03:58:47.795236Z → 03:58:50.975450Z → 03:58:56.114300Z → 03:59:16.244943Z` 严格递增 |
| **V2** | Mount/Unmount 时序被**多快照差分**捕获（非恒等映射） | 迁移 **7 条**（虚拟侧 5 / 载体侧 2），只给区间宽度 20.131 s 不给迁移时刻；`MOUNT_ATTRIBUTION` 禁令进证据行 |
| **V3** | Pinning 给**时长下界**，不写点估计 | `vt-pinned-window`(tid=23) pinned×3 快照，下界 **8.319 064 s**、上界 **28.449 707 s**（`thread-vanished` 语义）；应用自述 `PIN_SECS=12` 独立对账**落在区间内** |
| **V4** | 身份**双路径**都有用例（标记优先、缺席退回栈帧） | 标记臂 `via_marker=3/3`（构造件，因本机 JDK 21 实测不输出 `virtual` 键）、栈帧臂 `via_stack=22/22`（真实夹具）；tid 交叠 **13 例**断言常驻 |
| **V5** | 容器组合语义无违规（容器归属 ≠ 提交者归属） | 6 个容器逐快照跑三条禁令（跨快照取峰值不累加）：平台池内虚拟线程 **0**、挂载只在 scheduler **true**、`ThreadPerTaskExecutor@74b2bd0d` 3 成员全虚拟、违规 **[]** |

**反空跑设计**（三项补验各自的判据都要求「夹具缺失 ≠ 通过」）：夹具不足 2 份 → 落 limitation 且 `overall` 降级为 CONDITIONAL；`report.rs` 的补验表头**恒打**，缺件时打 `[NOT_RUN] 缺 vp-*.json`；单快照场景必须让 V1/V2/V3 判红（V5 另加 `!snaps.is_empty()`）。

**补章期间修掉的三个真实缺陷**（报告 §17.8，不是 cosmetic）：`iso_to_epoch_ns` 对 `…Z` 结尾与 `00:00:00Z` 返回 `None`（期望值由 Python `datetime` 整数算法独立算出，不用实现回读）；`parkNanos` 未被认成 parked（真实夹具 vp-1 里出现 6 次 → 6 条定时等待虚拟线程被读成 `BUSY(推断)`）；`pool_semantics` 原先只看末份快照，导致 virtual-per-task 容器整行消失（该容器只在前三份可见）→ 改逐份跑禁令 + 峰值聚合。

**补章新增限制 6 条 + 风险 3 行**（§17.7 / §13）：快照样间隔（2~5 s）分辨不出挂载周期（park/unpark 周期≈700 ms）；挂载归属只能给载体侧计数；`virtual` 标记臂只能在构造件上验；JDK 25 臂不可测；ABSENT 与 0 的歧义；空容器不可见。

### 3.3 门禁接线（Stage 0.2 出口 + Stage 0.6 复验）

`scripts/quality-gate.sh` 现共 **30 个步名**（P5 的 28 + 新增两步），步名全集实测：`01-fmt … 24-poc-09 / 24b / 25-poc-12 / 25b-poc-12-selftest`。

| 变更 | 内容 | 依据 |
|---|---|---|
| 新增 **`25-poc-12`** | 跑 `poc-12-trace run`，探针 `POC-12 §15.4 关联策略判定表`，退出码 0/2 计通过 | 与 `16~19` 同构；rc=2 是 PASS_WITH_LIMITATIONS 的编码 |
| 新增 **`25b-poc-12-selftest`** | 跑 `poc-12-trace selftest`，探针 `POC-12 构造面自测表 汇总`，**不读夹具** | 与 `21b/22b/23b/24b` 同构；解决「新机未采集 / `--no-poc` 时判定表被空跑骗过」 |
| `run_poc` 探针扩展 | 探针串支持 `|` 分隔的**多片段**，逐个 `grep -qF` 全中才算真跑 | 向后兼容（无 `|` 时行为不变）；`18-poc-11` 现探针为 `§14.4 通过条件|POC-11 §14.3 P6 补验判定表` 两段，否则补验表不被执行也算绿 |
| `poc/Cargo.toml` members | **12 → 13**（新增 `poc-12-trace`） | 计划 0.2 |

`--no-poc` 时 25/25b 与其余 PoC 实跑步同样记 `SKIPPED(--no-poc)` 并在 `summary.txt` 留痕，不因新步改变跳过语义口径。

---

## 4. 夹具与 golden 入账（Stage 0.5 已交付）

**实测（Stage 0.5 完成后逐项核对，非计划复述）**：

| 项 | 交付内容 | 证据 | 状态 |
|---|---|---|---|
| `tests/fixtures/trace/` 新增 | **GD-P25**（OTLP/JSON 主件）/ **GD-P26**（OTLP/Protobuf 主件）/ **GD-P27**（负样本集）/ **GD-P28**（JSON 数值枚举臂）/ **GD-P29**（pb 未知字段臂），每件 `<GD-id>-<name>/{raw/<文件>, meta.yaml}` | 入库 sha256 前缀 `0c6dbaa3` / `e443a898` / `3f079e0a` / `5425bdaf` / `e846ea8f`；size 146 866 / 44 812 / 288 / 142 810 / 50 578 B | **已入账** |
| 入库方式 | `poc/poc-12-trace/tools/install-fixtures.py` —— **只**自动采 `size_bytes` / `sha256`；`expected` 的每个数字是人工核对两份独立证据（`otlp-census.py` + `POC-12-console.txt`）后**写死的字面量**，不在运行时回读清单器 | 脚本头注释即写明该纪律；改任一数字需同时改脚本 | 已入账 |
| `meta.yaml` 完整度 | 每件按 `JPA-09-003 §10.3` 七项 + `JPA-08-004 §5.2` 十项全填（含 `collect_command` / `jvm_args` / `sampling_settings` / `sanitise_rules` / `contains_personal_data: false`） | `verify.sh` A 类逐件实校 size + sha + 全部 `expected` | 已入账 |
| `quality` 标注口径 | 五件均 **`VERIFIED`**、`reviewed: false`，**无一标 `GOLDEN`** —— 不因「是 POC 产物」自动升级 | 各 `meta.yaml` 的 `quality:` 行 | **纪律守住** |
| GD-P20 | `quality=RAW` **保持不动**；但其 sidecar 此前**从不进 A 类扫描**（平铺式 `*.meta.yaml` 不在 `find` 名单内），修好扫描后首次真校验 **5/5 通过** | `verify.sh` 的 A 类 `find` 扩展 + `TEMPLATE.meta.yaml` 排除 | 守护缺口已修（⇒ **PD-24** 次级命中） |
| 跨来源断言处置 | GD-P20 的 `unresolvable_thread_name_count == 1` 真值取决于**第二个夹具**（GD-003 线程 dump），不是本文件内在事实 → 移入新增 `expected_cross_source:` 块并写明理由；**拒绝为凑绿在文件内编一个近似定义** | `GD-P20-synthetic-otlp-spans.meta.yaml` | 按事实分区（R-23） |
| `INDEX.csv` | 55 → **60 行**（新增五行，18 列齐全，`quality=VERIFIED` / `status=COLLECTED`；`expected_summary` 首段是说明文字、`;` 后是断言，度量名与 `otlp-census.py` 词表逐字一致） | `tests/fixtures/INDEX.csv` | 已入账 |
| `bash tests/fixtures/scripts/verify.sh --index` | **rc 0**：B 类校 53 行 / QUARANTINE 0 / PLANNED 跳过 6 / UNVERIFIED 1（跨来源那条）/ EXTERNAL 4，断言 **264** 条；A 类（`--no-index`）断言 **315** 条全过 | 本节即复跑证据，命令见 §9 | **出口门达成** |
| `verify.sh` 接线 | ① `compute_metrics` 新增 `DS-TRACE)` 分支（调 `otlp-census.py`，失败给 `otlp_census_status|FAILED` 哨兵而不是空表）；② 布尔断言分支（`== false` 不再被当度量名 → MISSING）；③ 单引号字符串字面量分支（`span_id_set_sha == '4cad…'`）；④ `meta_expected` 支持「引号项 + 行尾注释」 | `tests/fixtures/scripts/verify.sh` | 已接线 |
| 独立清单器 | `tests/fixtures/scripts/otlp-census.py`（JSON + protobuf 双臂，与 `poc/poc-12-trace` **无共享代码**；补 `explicit_link_count` 与 `span_link_count` 同值两名以免改写已归档证据） | 该脚本首跑即报出 POC-12 首轮 pb 臂的字段号缺陷（⇒ **D-98 / PD-24 / R-63**） | 已建并生效 |
| `tests/golden/trace/*.yaml` | **3 件**：`GD-P25-jdk21-otlp-json-spans.yaml`（结构 26 数 + 跨域输入 15 数 + 六策略三数 + 闭合式 + 悬空 6 对逐 id + tid 反查 6 条 + S5 证据清单 + 五条件逐数）、`GD-P26-GD-P28-GD-P29-cross-arm.yaml`（三臂 + 字段号表 + 未知字段 720/2/722 分解）、`GD-P27-negative-and-GD-P20-synthetic.yaml`（文件口径 3 与解码口径 2 并存 + 畸形输入四类实际行为） | plan 要求的「span 数 / 孤儿 parent 数 / 缺线程名数 / 不可关联数」四类锚点全部逐数落表 | **已建** |
| `tests/golden/thread/*.yaml` | **2 件**：`GD-S07-deadlock-wait-graph.yaml`（死锁环 **2** + 逐跳 `thread→lock→owner` 行号 `142/154`、`153/143`、`164/191`、`180/175`，另记 `jstack -l` 件行号整体 −1 的成因）、`POC-11-deadlock-modes-11-dumps.yaml`（11 份快照 × mode × 环数 × JVM 自述，**11/11 一致**，含 4 份反例件） | 数字全部来自 `tests/fixtures/scripts/waitgraph-census.py` 的实测输出 + 逐份 `grep -c "Found one Java-level deadlock"` | **已建** |

**顺带查出的对账口径错数（⇒ 新增 PD-25）**：入口计划与 `POC-11-实验报告.md` 均写「与 POC-11 的 **11 份 dump + 6 种 Deadlock mode** 对账」，但 `poc/poc-11-analysis/java/Deadlock.java` 的 `switch` 实际是 **7 个分支**（`deadlock` / `threeway` / `notdeadlock` / `selflock` / `monitor` / `io` / `lifecycle`；文件头注释只列了 5 个，`io` / `lifecycle` 后加而未同步）。按 6 类建对账会**少校一类场景**且 11 份快照无法自然分桶。已回改报告该行，golden 以代码为准记「7 mode / 11 快照」。

**本轮同时修掉自己的两处登记缺陷（⇒ 新增 PD-26）**：本文件与 `JPA-P0-001` / `JPA-P0-003` / `JPA-P0-技术风险登记表.md` 共 15 处把 Stage 0 的事件日期写成 **2026-12-04**，而实测当日是 **2026-12-03**（`HEAD=ce34bb1` 提交于 2026-12-03 10:06，POC-12 产物 mtime 2026-12-03T13:21:14+08:00）。未来日期会让「时效」类判定（O9 的 FRESH 判据）失去意义，已全部改回。

**判定**：夹具与 golden 入账**完成**。Stage 0 出口门三件（`25/25b` 跑绿 + `verify.sh --index` rc 0 + Stage 0 单 commit）见 §8。

---

## 5. 偏差登记（D-91 起）

| ID | 类别 | 偏差 | 事实与依据 | 处置 / 解锁条件 |
|---|---|---|---|---|
| **D-91** | 范围（O1 直接后果） | §4.7 DoD 的「统一关联工作区」与「§2.2 宽口径补齐声明」不在本轮交付；版本停 `0.5.0`、nav 不翻转 | `JPA-09-005 §4.7` 字面要求；O1 裁定与 P4 **D-61** / P5 清单 §1.1 裁定 C 同构 | 记为**已知不自洽扩大**：P6 后 CLI 有 thread/lock/trace 命令而 Desktop 五个页全 `Reserved`。**解锁条件唯一**：M3 收口轮宣布 1.0.0 后同轮 bump + nav 翻转（不得只做其一）。⇒ 同 **R-55** 语义扩展 |
| **D-92** | 架构（O4） | **不建 `collector-otel`**，偏离 §4.7 字面交付物清单 | `JPA-09-003 §14` 把全部 `collector-*` 排 P7；§4.4.6 职责属在线语义，与本轮「离线接入」正交 | 离线 OTLP 接入归 `parser-otel` + `data-format` 组合根（builtin 第 6 位）；`collector-otel` 随 P7 在线门禁建档。处理法与 P5 **D-79**（`analysis-gc`）同构，Stage 6.6 回写追溯矩阵 §3.7 时一并说明 |
| **D-93** | 技术选型（O3） | OTLP **自研 protobuf wire reader + proto3 JSON 映射**，偏离 `JPA-03-009 §18.2`「建议用 Protobuf 代码生成」 | 零新增外部依赖 + `build.rs`/`protoc` 会绑死版本破坏 CI 可复现；与 JFR / HPROF 自研解码同构；POC-12 四臂交叉已证该路径可行（§3.1） | 走**规范回写**：Stage 6.6 在 `JPA-03-009 §18.2` 补「本仓库选择自研解码的理由与约束（未知字段逐层保留、深度/长度上限、fuzz 兜底）」；残留风险 ⇒ **R-59** |
| **D-94** | 能力范围 | OTLP **Metrics / Logs 信号本轮显式 `Unsupported`**（计数上报，不静默丢弃） | §4.7 的「OTLP 数据接入」字面含三信号；`JPA-02-009` 的 Metrics/Logs 本体与解析 WP 未排进 P6 | `parser-otel` 只接 Trace 信号，`SignalCounts::unsupported_total()` 以 issue 码 `otlp_issue::SIGNAL_UNSUPPORTED` 进质量摘要（原写 `unsupported_signal_count` 是计划口径名，实现无此字段 ⇒ P6 清单 **D-101**）；`normalizer.rs` 的 Resource → `JvmInstance` 对不上就保持 `None`。Metrics/Logs 归后续信号轮 |
| **D-95** | 规范完整度 | `JPA-04-007` 三节写占位（§17 索引与保留策略、§20 可视化页面、§23 版本演进） | O1 冻结的直接后果（计划 0.1 允许，但要求写明归属轮次与依据） | 已按 §2.2 的切分写明；**死锁与锁竞争语义未省**（§9/§10/§11 共 141 行）。产品可见性轮补齐 §20，存储收口轮补齐 §17 索引位 |
| **D-96** | 证据来源 | POC-12 的 OTLP 由**测试应用自产导出器**生成，字段号取公开 `opentelemetry-proto` v1 规范，**非真实 OTel SDK 产物** | 计划 0.2 明写此路线（无网络、无 jar）；报告 §12 限制 8 | 交叉验证靠**四臂 + 三方对齐**（JFR 锁事件 × span 时间窗 × `jstack -l` ownable），且必须含语义锚点（`spans_with_attrs`）。真实 SDK 数据到位后**只换夹具不换阈值**（报告 D9）；若需调阈值才过，判 FAIL 而非放宽 ⇒ **R-57** |
| **D-97** | 环境 | 兼容性结论只在 **macOS arm64 单机 + JDK 21 arm64 + JDK 8 x86_64（Rosetta）** 成立；**JDK 25 臂无法实测**；Docker daemon 未运行故容器维度不参与结论 | 同 P5 **D-89** 族、P3 **R-38**；本机 Toolchain 事实 | 报告与清单一律**不写「兼容 JDK 25」**；虚拟线程身份走双路径（标记优先 + 栈帧退回）两侧都留测试，标记臂只能在构造件上验（§3.2 V4）⇒ **R-60** |
| **D-98** | 证据链（Stage 0.5 执行中发现） | POC-12 **首轮的 OTLP/Protobuf 臂不是规范编码**：自产导出器把 `Span` 写成 `attributes=14 / events=9 / links=11 / status=13（Status.code=2）`，而 `trace.proto` 应为 `9 / 11 / 13 / 15（code=3，message=2）`。首轮据此归档的 `otlp/*.pb` 与全部判定表数字**已被本轮重采作废**（`S2 144/0/36 → 97/0/83`、`S4 111/0/2 → 115/0/3`、digest `ca0cd4b35279a858 → 4cad6d4a85118f4a`） | 该缺陷是在为 Stage 0.5 建**独立清单器** `tests/fixtures/scripts/otlp-census.py` 时暴露的（首跑 `.pb` 直接报 `unsupported wire type 4 at field 12`）。入账前必须修，否则 Stage 3 的 `parser-otel::messages.rs` 会把错号码表固化进产品代码，且任何真实 OTLP 消费者读这批夹具会得到「180 条无属性 Span」 | 已修四处（`java/Otel.java` / `src/otlp.rs` / `tools/cross_decode.py` / 两处测试构造件）+ **重采重跑**（`collect.sh` → `run` → `selftest`），报告 §10.1 就地保留初稿缺陷说明不静默删除。夹具入账一律用**重采后**的 sha（`otlp-trace.json=0c6dbaa313fbc5cc` 等，见 §4）。⇒ **R-63**
| **D-99** | 证据链（Stage 5 执行中发现） | GD-P25 golden 的行级清单 `tid_inferred_spans` 六条是**手工拟名**，与夹具实测不符：写成 `housekeeping-0/32`×3、`caller-0/36`×2、`lock-contender-0/31`×1，而 tid 31 / 32 / 36 在两份 `jstack -l` 快照里**根本不存在**，真实反查结果是六条全指 `tid 43 → fjp-worker-0` | Stage 5 写 `golden_trace.rs` 的逐条断言时对夹具复算暴露。该清单在入账时**没有任何来源通道**——§4 记的两条通道（A 臂 `otlp-census.py`、B 臂 POC-12 console）只产**计数**，行级成员不在其输出里，于是「表有来源」的形式合规掩盖了「本行无来源」的实质缺口。若沿用原表，C1 推断侧会读成「三个线程各若干条」，而真实形态是**同一个池线程先后服务 6 条 trace**——正是池复用上限护栏要拦的那个形状 | 已改三处：① 给 `otlp-census.py` 加 `--tid-rows` 模式（OTLP 属性侧 `jpa.tid` × jstack 线程头两侧交叉，JSON / protobuf 双臂逐行同值），让行级清单有**可复算**的来源；② golden 就地重写六条并保留原错值的说明块，不静默删除；③ 计数面（150 / 6 / 0 / 156）不动——三处独立一致，错的只是清单。⇒ **PD-28 / R-64** |

---

## 6. 纪律偏差（PD-20 起）

| ID | 纪律偏差 | 事实 | 纠正措施 |
|---|---|---|---|
| **PD-20** | **规范缺项 GAP-1 逾期三个里程碑后才补齐** | `JPA-P0-001` 的 GAP-1 原计划时点是「**P3 结束前**」（P3 的死锁 WP-P3-010/011 已需要引用它），实际补齐于 **2026-12-03 的 P6 Stage 0.1**；期间 P3 / P4 / P5 三轮均未补，只靠 R-12 门禁「压住 WP-P6-004~006 不进 READY」兜底。同族缺口 GAP-2（`JPA-07-009`，原计划 P2 结束前）**至今仍未补**，是同一纪律的第二次命中 | 门禁兜底本身有效（三个里程碑没有误放行引用缺项的 WP），但**「靠门禁压住」不等于「按时补齐」**。新纪律：规范缺项必须在**下一个引用它的工作包进 READY 之前**完成，不得连续顺延；本条已在 `JPA-P0-001:91` 预引用，本节为正式定义处。GAP-2 转 P7 入口项并显式挂账 |
| **PD-21** | **引用规范条款时未取原文，凭印象写条数** | POC-12 报告 §8.3 初稿写「`JPA-09-004 §15.5` 原文只列 4 条通过条件，C5 是按 plan 追加」并据此准备登记一条 D 类偏差；逐字复核 `docs/JPA-09-004《技术验证与 PoC 计划》.md:875-881` 后确认**原文就是五条**，第五条字面「缺失 Span 不会被伪造」——C5 是规范要求项，不存在偏离 | 报告已就地加「口径更正」块（保留初稿说法供追溯，不静默删除），本条登记为纪律偏差而非偏差。新纪律：**任何「规范原文列了 N 条」的表述必须附 `sed -n` 取到的行号区间**；缺行号的条款引用一律视为未核实 |
| **PD-22** | **P5 声称「R-53~R-55 已同步登记风险表」，实际主表无行** | `JPA-P5-首轮交付物清单.md` 首段写「R-53~R-55 已同步登记 `JPA-P0-技术风险登记表.md`」，实测当时该文件主表行数 **45**、最后一行是 **R-45**，R-46~R-55 十项**只出现在「变更记录」的叙述文本里**，未成为可逐行检索 / 逐行改状态的风险条目——「登记」与「叙述」被混用 | **本 Stage 已修正事实**：`JPA-P0-技术风险登记表.md` 主表补行 R-46~R-55（内容取 P5 入口文档 §3.3 与 P5 清单 §7 的原始登记语，**不改任何原判定**）+ 新开 R-56~R-62，补行后主表行数 **45 → 62**（`grep -c "^\| R-"` 实测）。新纪律：**「已登记」的判据是主表存在该 ID 行**，变更记录只写状态迁移与新增事实 |
| **PD-23** | **门禁脚本的判据在权威轮之间被改动（`18-poc-11` 探针 1 段 → 2 段）** | §3.3 的探针扩展使 P5 权威轮 `20261203T013941Z` 的 `18-poc-11.log` 不再满足当前脚本判据（旧日志无「POC-11 §14.3 P6 补验判定表」）——若直接沿用旧轮，会得到「脚本绿但证据是旧判据」的假象 | 已重跑含补验的 `poc-11-analysis` 并回写 `poc/reports/data/POC-11-{console.txt,analysis.json}`（同源件，`grep -c "/Users/"` = 0）；P6 的**唯一权威门禁轮必须整轮重跑**（Stage 6.4，30 步），不得拿 P5 归档轮的部分步数当 P6 证据。作废/沿用关系在清单 §1 的 Git 状态行如实登记 |
| **PD-24** | **「三臂交叉」实为两臂同源，且把无 schema 的 `protoc --decode_raw` 当成独立验证** | POC-12 首轮据「三臂逐数一致」宣布解码面 A1 证据成立，但：① 臂 1（`src/otlp.rs`）与臂 2（`tools/cross_decode.py`）**共用同一张写错的 Span 字段号表**（臂 2 还把 `KNOWN["Span"]` 写成 `set(range(1,17))`，把号码错位伪装成「字段已知」）；② 臂 3 `protoc --decode_raw` **不带 schema**，只按号码转写，结构上不可能接住号码错位。三项「独立」全绿，缺陷却在真实 OTLP 消费者身上才暴露（⇒ D-98）。次级命中：`tests/fixtures/trace/GD-P20-synthetic-otlp-spans.meta.yaml` 用扁平 `*.meta.yaml` 命名，而 `verify.sh` 的 A 类扫描是 `find -name meta.yaml` —→ 该 sidecar **从未被校验过**，且其 `file:` 相对 `FIXTURES` 根、与 `verify_sample` 的 `$dir/$file` 解析不兼容 | `JPA-09-004 §22.3` 要求证据独立，本条是其违反形态的新子类型：**「共享同一处人工转写」也算同源**，与「抄被测实现的常数」同罪 | 新纪律三条：(1) 声称「N 臂交叉」必须**逐臂列出实现与数据来源**，任一臂与被测实现共享号码表/常数即降级为「自洽检查」不算交叉；(2) 无 schema 的对照（`--decode_raw` 一类）只能证「线型自洽」，**必须再叠一条语义断言**（本轮为 `spans_with_attrs`）才能支撑「编码符合规范」的结论；(3) 字段号/魔术数一类**人工转写表**必须有独立的钉桩测试（`tests/otlp_field_table.rs`），禁止只靠「跑通就算对」。GD-P20 的 sidecar 缺口在 §4 夹具入账时一并补齐并登记 |
| **PD-25** | **对账口径的 mode 数与代码不符（写成 6 种，代码是 7 个分支）** | Stage 0.5 建 `tests/golden/thread/` 时逐份核对：`POC-11-实验报告.md:64` 与本入口计划均写「11 份 dump + **6 种** Deadlock mode」，而 `poc/poc-11-analysis/java/Deadlock.java` 的 `switch` 有 **7** 个分支（`deadlock` / `threeway` / `notdeadlock` / `selflock` / `monitor` / `io` / `lifecycle`），文件头注释只列 5 个——`io` / `lifecycle` 是后加的而注释与报告均未同步。这不是笔误级问题：Stage 4 若照 6 类建对账，会**少校一类场景**且 11 份快照无法自然分桶，而「11/11 一致」这句话仍会显示为通过 | 新纪律：**对账口径的分母必须来自代码而不是报告转述**（`grep -c 'case "' Deadlock.java` 一条命令就能钉住），golden 里同时记「实测份数 / mode 分支数 / 报告声称数」三行，三者不等即判红。已回改 POC-11 报告该行并在 `POC-11-deadlock-modes-11-dumps.yaml` 留口径纠正块 |
| **PD-26** | **本轮权威文档把事件日期写成未来日（15 处 2026-12-04，实际 2026-12-03）** | Stage 0.5 核 `POC-12` 产物 mtime 时发现：五件 OTLP 的 mtime 是 `2026-12-03T13:21:14+08:00`、`HEAD=ce34bb1`（P5 收口）提交于 2026-12-03 10:06，而本文件（4 处）、`JPA-P0-001`（3 处）、`JPA-P0-003`（2 处）、`JPA-P0-技术风险登记表.md`（6 处）把 GAP-1 补齐 / POC-12 判定 / R-63 登记等事件统一写成 **2026-12-04**。日期是从上一轮 P5 文档的「次日推进」惯性推出来的，没有跑 `date` | 15 处已全部改回 2026-12-03。新纪律：**文档里的日期一律取命令实测**（`date` / `stat -f "%Sm"` / `git log -1 --format=%ad`），不得由「上一轮日期 + 1」推得——未来日期会让 O9 的 FRESH 时效判据（`src_digest` + 三行时效）失去意义，也会让偏差的「逾期」结论算错方向 |
| **PD-27** | **门禁步骤绕开自己写的 sessions 路径，直跑 `cargo fuzz run` 污染入库语料（且编号跨轮未落表）** | Stage 3 的 `parse_otel` 冒烟直接对 `fuzz/corpus/parse_otel/` 跑，libFuzzer 把过程语料回写进入库目录（27 → 865 个文件），而 `scripts/quality-gate.sh` 的 `20-fuzz-smoke` 早已规定「先复制到 `fuzz/sessions/<stamp>/` 再喂」。处置复核记在 `docs/reports/evidence/POST-DOCS-VERIFY-P6R3-fuzz-otel-smoke.txt` 并写了「⇒ PD-27」，**但本表当时没有落这一行**——引用一个未登记的编号，本身是同一类纪律缺口 | 已按证据文件复核：`git clean -fd fuzz/corpus/parse_otel` 后回到 27 个文件（与索引内 27 个 `A` 状态种子一致）、`bash fuzz/seed-corpus.sh` 复跑幂等（124 个种子、`git diff` 为空）、其余五个语料目录未被触碰。新纪律两条：(1) **门禁步骤必须走门禁函数**（`scripts/quality-gate.sh --fuzz`），临时冒烟不得用直跑方式出结论；(2) 证据文件里出现的 `⇒ PD-xx / R-xx` 编号必须**同轮**在本表落行，跨轮补记要写明是补登记 |
| **PD-28** | **golden 表把「计数有来源」当成「行级清单有来源」** | Stage 0.5 入账时本文件头写明「每个数字都是人工核对后写死的字面量」，两条来源通道确实覆盖了结构面 22 项与 C1~C5 的计数；但 `tid_inferred_spans` / `evidence_spans` 这类**行级成员表**不在任一通道的输出里，属于「人工核对」四个字的空转区（⇒ D-99 命中前者；后者本轮逐条复核，四条 `span` / `thread` / 锁属性与夹具一致，未出错） | 新纪律：golden 里**每一块**都要标可复算的来源命令，计数与行级清单分别标注；无来源命令的行级块一律先补通道再入账。已给 `otlp-census.py` 加 `--tid-rows` 并把命令行写死在 golden 块头；Stage 6 权威轮增加「按 golden 来源命令逐块重跑、输出与表内文本行 diff 为空」一步 |


---

## 7. 技术风险（R-56 起，同步进 `JPA-P0-技术风险登记表.md`）

| ID | 风险 | 等级 | 触发信号 | 应对与降级 |
|---|---|---|---|---|
| **R-56** | **规范类型名与 domain 实现漂移**：`JPA-04-007` 已定稿的 `LockType` 九值 / `LockContention`（owner 可空、evidence 非空）/ 七条类型约束若在 Stage 2 建档时被「就近改一个」，GAP-1 的补齐就白做 | T1 | `crates/domain/tests/enum_cardinality.rs` 基数与规范 §4/§19.5 不符；或规范被就地改写以迁就实现 | 冲突时**先改 domain、再回写规范并注明时点**；基数 `ALL` + `SPEC_TAGS` + `schema_version` 三处守卫逐个登记新枚举；死锁/锁竞争语义章节视为冻结面 |
| **R-57** | **自产 OTLP ≠ 官方 SDK 数据**导致关联策略结论可信度受质疑（§3.1 四臂只证「解码自洽 + 与 `protoc`/Python/清单器一致」，不证「真实 SDK 会这么发」） | T1 | 接入真实 SDK 产物后出现大面积 `Unsupported` 或误归属 > 0 | 交叉验证靠三方对齐（JFR 锁事件 × span 时间窗 × ownable 持有）；报告已显式披露（⇒ D-96）；真实数据到位后**只换夹具不换阈值**，需调阈值才过即判 FAIL |
| **R-58** | **OTLP 无魔数误识别**：判定只能靠内容证据，可能把 OTLP 认成 Thread Dump / Profile 文本载体，或反向误判 | **高**（本轮已量化） | `data-format` 的 6 个 builtin 之间出现同一输入两个检测器都说像 | `detector.rs` 用「内容证据 + 必需字段回读」双门槛，沿用 `parser-thread-dump::detector` 与 WP-P3-001 text-carrier 判据范式；**歧义一律判「不识别」而非猜格式**（`§16.4` 禁令）；Stage 3 必须补**双向**负例夹具（OTLP 喂进 thread-dump 检测器仍判不匹配 / 反之） |
| **R-59** | **自研 protobuf 字段覆盖不全**：真实外部 OTLP 含本轮未实现的字段号（⇒ D-93 的直接代价） | T1 | 真实样本的 `unknown_field_count` / `unsupported_value_count` > 0 且落在关键字段 | 未知字段**逐层保留 + 计数上报**（POC-12 实测 722 条全部保留、未误读成零值）；未识别枚举落 `Unknown` 禁回落零值；fuzz 第 6 目标 `parse_otel` 兜底；只在**字段号表**层面补齐，不改架构 |
| **R-60** | **虚拟线程语义的 JDK 版本差异不可测**（本机无 JDK 25 臂，`virtual` 标记路径只能在构造件验） | T1 | 新版 JDK 输出显式标记或排版变化，栈帧判据失效 | 身份判定双路径都留测试（§3.2 V4）；不写「兼容 JDK 25」（⇒ D-97）；tid 交叠断言常驻，防止后续为省事改成「按 tid 区间猜」 |
| **R-61** | **关联置信度出现第二套类型**：Stage 2 建模与 Stage 5 算法各建一套 verdict/confidence，破坏单一数据契约 | T1 | `crates/domain` 或 `analysis-trace` 里出现新的 `Confidence` / `CorrelationVerdict` 定义 | 强制复用 `crates/query/src/correlation.rs` 既有三元组「来源 + 关联方法 + 置信度」；差分入口继续消费 `profile.rs` 的 `ComparabilityVerdict`；**外加一条 domain 内 grep 断言**防漂移（架构守护之外的第二道） |
| **R-62** | **快照采样频率不足以支撑「挂载时长」类结论**（补验已量化：park/unpark 周期≈700 ms，快照间隔 2~5 s） | **高** | WP-P6-002 的输出里出现「单次挂载 X ms」 | `vthread_timing::MOUNT_ATTRIBUTION` 常量钉住禁令（单份快照只给「挂载中的载体条数」）；挂载时序只能用载体侧 MOUNTED→IDLE 迁移与新载体出现作证；pinning 只给下界 + 两种语义上界 |
| **R-63** | **OTLP 字段号表与真实 SDK 漂移**：本仓库的号码表（`trace.proto` 的人工转写）散落在 `poc/poc-12-trace` 与未来的 `crates/parser-otel/src/messages.rs`，任一处写错都会「自洽地全绿」（⇒ D-98 实证） | **高**（已命中一次） | 真实 OTLP 样本的 `attributes` / `events` / `links` / `status` 整片为空，而 `unknown_field_count` 异常升高 | 号码表**只允许有一处权威定义**（Stage 3 落在 `parser-otel::messages`）+ 每字段号写来源注释；P6 侧保留 `poc-12-trace/tests/otlp_field_table.rs` 按规范手工拼字节钉 9/11/13/15，并断言旧号码必须判 unknown；夹具侧 `otlp-census.py` 的表**分开书写、互不回读**，两表不一致即由 `tests/fixtures` 的 DS-TRACE 逐数对账翻红；fuzz 第 6 目标兜底 |
| **R-64** | **golden 的行级清单无来源通道，与实测漂移却仍全绿**（⇒ D-99 形态：计数对得上、成员列表写错） | T1（已命中一次） | `golden_trace.rs` 的逐条断言与被测实现被同时改到错值；或表内成员与夹具复算不一致而门禁无感 | 行级清单必须来自 `otlp-census.py --tid-rows` 一类**可复算命令**并把命令写进表头；Stage 6 权威轮加「golden 来源命令重跑 diff 为空」一步兜底；推断侧的池复用护栏由 `jvm_link.rs` 单测（`a_tid_reverse_lookup_stops_at_the_reuse_ceiling`）与 `golden_trace.rs` 的 `c1_inferred_rows_are_exactly_the_golden_six` 双侧断言共同钉住 |

**既有条目的同步刷新**（不新开号）：**R-23**（期望值同源自证）→ 补入 Stage 0.5 的新命中形态「**共享同一处人工转写的号码表也算同源**」（⇒ PD-24），整行**不关闭**只加实例；**R-06**（跨线程上下文关联正确性，关联 POC-12）→ 状态转「**已量化并缓解（限定在离线夹具上）**」，仍不整行关闭（真实 SDK 数据未接，⇒ R-57）；**R-12**（规范缺项拖延）→ 见 §2.1，转「部分闭环」；**R-31**（`-l` 决定可观测面）→ POC-12 新增对照实测（`jcmd Thread.print` ownable **0 段** vs `jstack -l` **各 1 条**），归因结论不变；**R-55**（CLI/Desktop parity）→ 语义随 D-91 扩大到五个能力面。

---

## 8. Stage 0 出口门判定

| 门 | 判据 | 实测 |
|---|---|---|
| G1 GAP-1 定稿且 RTM §4 第 3 条解除 | `diff` 与 04-006 不同 + 矩阵 `:224` 已改写 + R-12 状态更新 | **PASS**（§2；R-12 整行按「部分闭环」记——本行同时挂 GAP-2 ⇒ P6 清单 **D-103**） |
| G2 WP-P6-004~006 转 READY | §2.3 三行条件齐 | **PASS** |
| G3 POC-12 = PASS 或 PASS_WITH_LIMITATIONS | 六策略误归属 0、五条件未达 0、限制逐条登记 | **PASS_WITH_LIMITATIONS**（rc=2，8 条限制） |
| G4 POC-11 三项补验落地 | V1~V5 全 PASS + 补章 §17 | **PASS**（rc=0） |
| G5 入口判定文档 | 本文件 | **PASS** |
| G6 夹具与 golden 入账 | `INDEX.csv` 新行 + `verify.sh --index` rc 0 + 两套 golden | **PASS**（§4：五件 GD-P25~P29 入账、INDEX 60 行、`--index` rc 0、trace 3 件 + thread 2 件 golden） |
| G7 门禁接线可跑 | 30 步名存在、`25`/`25b` 探针串在日志出现、`bash -n` 通过 | **PASS（已按门禁原样实跑两步）**：`bash -n` 通过；`25-poc-12` rc=**2**（CONDITIONAL 算通过）+ 探针 `POC-12 §15.4 关联策略判定表` 命中 **1**；`25b-poc-12-selftest` rc=**0** + 探针 `POC-12 构造面自测表 汇总` 命中 **1**、脱敏 0 命中。另证**幂等性**：`run --console` 重跑后 `POC-12-console.txt` 与归档件**逐字节相同** ⇒ 门禁步不会漂移已归档的报告引用数据。30 步整轮复验随 Stage 6.4 权威轮 |
| G8 Stage 0 单 commit | 计划 6.8「每 Stage 一个 commit」 | **待办**（本节判定的落盘即 G8 前置；G1~G7 现已全部达成，出口只差提交） |

**判定：G1~G7 全部达成（G7 含两步的原样实跑与幂等证据）；仅 G8（Stage 0 单 commit）未落 ⇒ Stage 0 出口只差提交这一步**（计划 §3 原则 2「门禁前置」；Stage 1 不得在 G8 之前开始改 `crates/`）。

---

## 9. 可复算命令（本文件每条判定的复跑方式）

```bash
# G1 GAP-1 机械可检面（必须输出 DIFFERENT，且头部自述是 04-007）
diff -q "docs/JPA-04-006 GC 分析引擎规范.md" "docs/JPA-04-007 线程与锁分析规范.md" || echo DIFFERENT
head -4 "docs/JPA-04-007 线程与锁分析规范.md"

# G2/G3 POC-12 两个判据步（run rc=2 算通过、selftest rc=0；探针串必须各出现 1 次）
cd poc && cargo run --offline --release -p poc-12-trace -- run | grep -c "POC-12 §15.4 关联策略判定表"; echo "rc=$?"
cd poc && cargo run --offline --release -p poc-12-trace -- selftest | grep -c "POC-12 构造面自测表 汇总"

# G4 POC-11 补验（rc=0；两段探针都要有——第二段是本文件 §6 PD-23 的新判据）
cd poc && cargo run --offline --release -p poc-11-analysis -- run \
  --console ../poc/reports/data/POC-11-console.txt --json ../poc/reports/data/POC-11-analysis.json
grep -c "§14.4 通过条件" poc/reports/data/POC-11-console.txt
grep -c "POC-11 §14.3 P6 补验判定表" poc/reports/data/POC-11-console.txt

# 脱敏自检（必须 0）
grep -c "/Users/" poc/reports/data/POC-11-console.txt poc/reports/data/POC-12-console.txt

# 门禁步数与脚本可解析性（30 个步名）
bash -n scripts/quality-gate.sh && grep -oE 'run_poc "[0-9a-z-]+"' scripts/quality-gate.sh | sort -u | wc -l

# 编号池边界（新条目必须从 D-91 / PD-20 / R-56 起，不得撞号）
grep -ohE "D-9[0-9]" docs/reports/*.md | sort -u | tail -3
grep -ohE "PD-2[0-9]" docs/reports/*.md | sort -u | tail -3
grep -c "^| R-" docs/reports/JPA-P0-技术风险登记表.md   # 实测值 63（45 + 10 补行 + R-56~R-63 共 8 新开）

# G7 门禁两步的复跑（与 quality-gate.sh:828/831 的调用形式**逐字相同**；25 rc=2、25b rc=0）
cd poc && cargo run --offline --release -p poc-12-trace -- run --console poc/reports/data/POC-12-console.txt; echo "rc=$?"
cd poc && cargo run --offline --release -p poc-12-trace -- selftest --console poc/reports/data/POC-12-selftest.txt; echo "rc=$?"

# G6 夹具自校验（Stage 0.5 出口门，必须 rc 0）
bash tests/fixtures/scripts/verify.sh                 # 全量（A 315 + B 264 = 579 条断言）
bash tests/fixtures/scripts/verify.sh --index         # B 类：INDEX.csv 驱动（53 行 / 264 条）
bash tests/fixtures/scripts/verify.sh --no-index      # A 类：meta.yaml 驱动（含五件新夹具）
bash tests/fixtures/scripts/verify.sh GD-P26        # 单件复跑
python3 tests/fixtures/scripts/otlp-census.py tests/fixtures/trace/GD-P26-jdk21-otlp-pb-spans/raw/otlp-trace.pb

# golden 的数字锚点复算（不得手改 golden 来迁就实现）
python3 tests/fixtures/scripts/waitgraph-census.py tests/fixtures/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/thread-dump.txt
for f in poc/poc-11-analysis/fixtures/threaddump/{deadlock,deadlock-l,monitor,monitor-l,io,threeway,selflock,notdeadlock,lifecycle,lifecycle-1,lifecycle-2}.txt; do \
  printf '%s ' "$(basename "$f")"; grep -c "Found one Java-level deadlock" "$f"; done   # 必须 1,1,0,0,0,1,0,0,0,0,0 ⇒ 11/11
grep -c 'case "' poc/poc-11-analysis/java/Deadlock.java   # PD-25：mode 分支数，报告转述必须与此一致

# 夹具登记一致性（INDEX 行数 60；五件的 sha 必须与 meta.yaml 逐字节相同）
wc -l < tests/fixtures/INDEX.csv
python3 poc/poc-12-trace/tools/install-fixtures.py --check
```
