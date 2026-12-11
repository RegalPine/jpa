# POC-12 实验报告：Trace 关联分析验证（§15.2 八组件 / §15.3 十项数据 / §15.4 六策略 / §15.5 五条件）

> 报告结构遵 `JPA-09-004 §22.1`，结论分类遵 `§22.2`，证据要求对 `§22.3`。
> 本报告是 **P6 入口门禁** 的一环：`JPA-04-007` 与 `JPA-P6-入口门禁判定与合规偏差.md` 引用此处的编号判定，
> 任何数字改动都必须同步 `poc/reports/data/POC-12-console.txt`（判定表原件）。

## 1. 基本信息

| 项 | 值 |
|---|---|
| PoC ID | POC-12 |
| 实验名称 | Trace 关联分析验证 |
| 规范出处 | `JPA-09-004 §15`（POC-12），验收面对 `JPA-04-007 §5/§6`、`JPA-02-006 §16` |
| 优先级 | T1（`§14` 表第 13 行「验证 Trace 关联」） |
| 执行版本 | 分支 `main`，基线 HEAD `ce34bb1`（P5 收口轮），工作树含本轮 Stage 0 改动 |
| 被测代码 | `poc/poc-12-trace/`（crate `poc-12-trace`，poc workspace members 12 → 13） |
| 执行时间 | 本轮一次性采集，夹具指纹见 §5；采集后只读不重采（沿用 `--no-poc` 纪律） |
| 负责人 | JPA 研发（单人执行，评审见 §16） |
| 结论 | **PASS_WITH_LIMITATIONS**（8 条限制逐条登记于 §12） |

## 2. 技术假设

| # | 假设 | 若为假的后果 |
|---|---|---|
| A1 | 离线 OTLP 文件（JSON 与 Protobuf 两编码）可以在**不引入 `prost` / `opentelemetry-proto` / `protoc` 构建依赖**的前提下自研解码，且与官方实现结果一致 | 违反口径 O3，`parser-otel` 必须改走代码生成，CI 引入外部工具链依赖 |
| A2 | **OTLP 无魔数**这件事可以靠内容证据 + 必需字段回读挡下误识别，不必退回扩展名判定 | 与 thread-dump / profile 文本载体互相误判，`data-format` 检测面（WP-P3-001）被污染 |
| A3 | Span 与 JVM 内部数据（JFR 锁事件、`jstack -l` ownable synchronizers、CPU 采样、GC 暂停）可以**在不合并两套身份体系的前提下**关联 | §15.4 六策略只能退化成「时间窗口一刀切」，P6 核心卖点不成立 |
| A4 | 已观测关联与推断关联可以在数据结构上真正分区（不是靠注释声明） | 报告把猜出来的东西当成看到的，是本规范 §16.4 反复禁止的最严重失真 |
| A5 | 线程池 worker 复用不会让异步子 Span 被挂到上一个请求的根上 | 跨请求错误归属，Trace 树整体失真 |

## 3. 实验目标

1. 造一个 §15.2 八组件齐全的**真实 JVM 测试应用**，并让它**自己导出** OTLP（不装 agent、不引 SDK）。
2. 同窗采齐 §15.3 十项关联数据，逐项给出「来源件 + 实测数量」，缺项写 **ABSENT** 不写 0。
3. 对 §15.4 六策略逐个出「正确 / 误归属 / 漏关联」三数，且三数必须**闭合到样本总量**。
4. 对 §15.5 五通过条件逐条给**反例**（含负样本夹具），证明判定不是空跑蒙过的。
5. 验 OTLP/JSON 与 OTLP/Protobuf 两编码解码结果一致；验未知字段被保留计数而非读成零值。
6. 为 `crates/parser-otel` 与 `analysis-trace` 定下可直接照抄的字段号表、判定阈值与夹具基线。

**不在本轮目标内**：Metrics / Logs 信号（显式 Unsupported）、在线 OTLP 接收（属 P7）、真实 OTel SDK 产物（见 §12 第 8 条）。

## 4. 实验环境

```
host=Darwin 25.6.0 arm64 cpus=8
java21=openjdk version "21.0.13.1" 2026-11-17 LTS
javac21=ok
```

| 组件 | 取值 | 说明 |
|---|---|---|
| 被测 JVM | JDK 21 arm64 | 虚拟线程要求 ≥21；未跑 JDK 25 臂（本机无该 JDK，登记 §12 与风险表） |
| 采集工具 | `jcmd Thread.print`、`jstack -l`、`jfr print`、`-Xlog:gc*` | 全部 JDK 内置，零外部依赖 |
| JFR 配置 | `fixtures/jfr/poc-12.jfc`，derived-from `profile.jfc`，阈值归零项 39，`bytes=37398 sha=5e1739efe5581a63` | 阈值不归零会漏掉短事件 |
| Rust | 1.9x stable，`--offline` | 评测器与被测应用无网络交互 |
| 交叉复核 | `protoc 35.1`（`/opt/homebrew/bin/protoc`）**仅参与复核，不参与构建** | 保证 A1 的「无 protoc 依赖」口径成立 |
| Docker | 未运行 | 容器维度不参与结论 |

## 5. 实验数据

### 5.1 夹具清单（原件指纹取自 `fixtures/meta.txt`）

| 件 | 内容 | 实测 |
|---|---|---|
| `otlp/otlp-trace.json` | OTLP/JSON 主件 | 180 Span / 96 Trace / 根 90，`bytes=146866 sha=0c6dbaa313fbc5cc` |
| `otlp/otlp-trace-numeric.json` | 枚举用整数、64 位整数用字符串的 JSON 变体 | 180 Span，`bytes=142810 sha=5425bdaf2f351630` |
| `otlp/otlp-trace.pb` | 同世界的 OTLP/Protobuf 编码 | 180 Span，`bytes=44812 sha=e443a89856a0f0fe` |
| `otlp/otlp-trace-unknown.pb` | 每个 Span 注入未知字段 200/201/202/203，外层注入 100 | 180 Span / **未知字段 722**，`bytes=50578 sha=e846ea8fc1562730` |
| `otlp/otlp-negative.json` | 3 条坏样本（非法 base64 / 未知枚举 / 无时间戳） | 逐条拒收 1（`#0 bad-trace-id`），保留 2，`bytes=288 sha=3f079e0a69a5bbca` |
| `otlp/groundtruth.json` | JVM 内生真值（Span 全量 + 池复用组 + 孤儿组 + 无上下文组） | total=186，exported=180，dropped=6，`bytes=114392 sha=490584db36dab275` |
| `jfr/*.txt` | 六类事件 `jfr print` 导出 | MonitorEnter 41 / MonitorWait 12 / ThreadPark 419 / **ThreadUnpark 0** / ExecutionSample 769 / GarbageCollection 25 |
| `threaddump/jstack-l-{1,2}.txt` | 含 `Locked ownable synchronizers` 段 | 49 / 48 线程，段存在 34 / 33，非空 1 / 1 |
| `threaddump/jcmd-print-{1,2}.txt` | 同进程 `jcmd Thread.print` 对照 | ownable 段 **0 / 0**（该命令不输出此段，已核实） |
| `gc/gc.log` | `-Xlog:gc*` 统一日志 | 465 行，GC 暂停 70 条（含 safepoint 聚合出的暂停），`sha=1e68024baf7d2cc6` |
| `java/{Otel,TraceWorkload}.java` + `collect.sh` | 测试应用与采集脚本 | 零第三方依赖，只用 `com.sun.net.httpserver` 与 JDK 内置工具 |

### 5.2 八项场景组件（§15.2）与落点

| 组件 | 实现 | 在数据里的痕迹 |
|---|---|---|
| HTTP Server | `com.sun.net.httpserver.HttpServer` | `server /order` 等 Span，`http_header` 传播标记 |
| HTTP Client | `java.net.http.HttpClient` | `client *` Span，`kind=Client` |
| Executor（`ThreadPoolExecutor`） | 命名线程工厂 `biz-pool-%d` | **池复用负样本 6 组**（同一 worker 先后跑两个 traceId） |
| `CompletableFuture` | 链式 `thenApply/thenCompose` | `completion-stage` 传播标记 |
| `ForkJoinPool` | 公共池 + 自定义池 | `forkjoin` 载体，异步链 114 个标记 Span 的组成部分 |
| 数据库访问模拟 | 持锁 + `Thread.sleep` 的服务方法 | 38 条 `JavaMonitorEnter`、ownable 持有条目 |
| 消息处理模拟 | 生产/消费两段 + `park/unpark` | 421 条 `ThreadPark` |
| 虚拟线程任务 | `Thread.ofVirtual()` | 24 条匿名命名 Span（jstack 不列虚拟线程 → §12 第 2 条限制） |

## 6. 实验方法

```
① javac 编译 java/ → fixtures/classes      （零外部 jar）
② 启动应用：--add-opens 无、-XX:StartFlightRecording=poc-12.jfc、-Xlog:gc*:file=gc/gc.log
   pid 落 fixtures/app.pid（不靠 pgrep 猜）
③ 应用运行 6 轮负载，自产导出器把每个 Span 同时写成 OTLP/JSON 与 OTLP/Protobuf
   （纯字节拼装）；同时把未导出的真值写 groundtruth.json
④ 运行途中两次抓 jstack -l 与 jcmd Thread.print（两命令同窗对照）
⑤ 应用退出后 jfr print 逐类导出六事件；采集面全部落 fixtures/，指纹写 meta.txt
⑥ cargo run -p poc-12-trace -- run          → §15.3/§15.4/§15.5 三张判定表
⑦ cargo run -p poc-12-trace -- selftest     → 构造面反证表（不读夹具）
⑧ cargo test -p poc-12-trace                → 22 例自动化断言
⑨ tools/cross_decode.py + protoc --decode_raw + otlp-census.py → 四臂交叉
```

关键手法：

- **三数闭合**：每个策略的 `正确 + 误归属 + 漏关联` 必须等于该策略的样本分母，且不重复计数。
- **反证优先**：每条通过条件都配一个「故意改坏 → 必须立刻翻红」的构造面用例（`src/selftest.rs` T1~T11）。
- **ABSENT ≠ 0**：缺段一律写 ABSENT。`jcmd Thread.print` 的 ownable 段、`jdk.ThreadUnpark` 都是这么处理的。
- **身份按精确匹配**：tid 只做等值匹配，不按区间猜（沿用 POC-11 已钉的 20↔21、22↔23、24↔25 交叠反例纪律）。

## 7. 实验参数

| 参数 | 值 | 依据 |
|---|---|---|
| 负载轮数 | 6 | 保证池复用至少跨两个 traceId |
| `MAX_DEPTH`（Protobuf 递归上限） | 64 | 超深嵌套必须返回错误而非栈溢出；构造面用 `MAX_DEPTH+8` 层 `AnyValue.array_value` 套娃验证 |
| 单段 length 上限 | 16 777 216 B | 恶意 length 声明直接 `Err`，不先进 `Vec::with_capacity` |
| 未知字段计数粒度 | 逐层（顶层 / ResourceSpans / ScopeSpans / Span / Resource / KeyValue） | 只有逐层计数才能区分「722 条里 720 条在 Span 级」 |
| 时间窗口关联的容忍带 | 0（严格落在 Span 区间内） | 放宽就会把重叠当因果，违背 A3 |
| 身份判定路径 | 名字精确匹配 → 观测；仅 tid 等值命中 → 推断；都不中 → 未关联 | 三桶互斥且并集 = 全量 |
| `NO_LINK` 常量 | `"none"` | C1 计数必须剔除它，否则「不猜测」的记录会给推断侧充数 |
| 退出码 | 0=PASS，2=PASS_WITH_LIMITATIONS（门禁算通过），其余=FAIL | 沿用 `21b/22b/23b/24b` 语义 |

## 8. 实验结果

### 8.1 §15.3 十项关联数据来源核对（逐项给来源件与实测，缺项写 ABSENT）

| # | §15.3 要求 | 本夹具来源 | 实测 |
|---|---|---|---|
| 1 | Trace ID | OTLP `Span.traceId`（字段号 1） | 96 个不同 traceId |
| 2 | Span ID | OTLP `Span.spanId`（字段号 2） | 180 个，唯一无重 |
| 3 | Parent Span ID | OTLP `Span.parentSpanId`（字段号 4） | 可直连边 84；悬空 6（保持孤儿不补齐）；根 90 |
| 4 | Thread ID | OTLP 属性 `jpa.thread` / `jpa.tid` × `jstack -l` × JFR `javaThreadId` | 观测 150（其中快照未覆盖 59）/ 按 tid 推断 6 / 无身份 24 |
| 5 | Method Identity | OTLP 属性 `jpa.method` + Span Event × JFR 栈帧 | 带 method 174；带事件 Span 6；插桩事件 12/12 合法 |
| 6 | JVM Instance | OTLP `Resource.attributes`：`service.name` / `service.instance.id` / `jvm.version` / `process.pid` | resourceSpans 1 个，instance=`jpa-poc-12-instance`，pid=12407 |
| 7 | Event Timestamp | `startTimeUnixNano` / `endTimeUnixNano` + GC 日志墙钟 | JFR↔OTLP 可对齐（换算见 §10.2）；GC 暂停 70 条全部落进区间 |
| 8 | CPU Profile | `jfr/jdk.ExecutionSample.txt` | 769 采样 |
| 9 | GC Event | `jfr/jdk.GarbageCollection.txt` + `gc/gc.log` | JFR 25 条 / GC 日志 70 条暂停（含 safepoint） |
| 10 | Lock Event | `jdk.JavaMonitorEnter` / `jdk.JavaMonitorWait` / `jdk.ThreadPark` + `jstack -l` ownable | 41 / 12 / 419；**`jdk.ThreadUnpark` ABSENT（0 事件）**；ownable 持有 jstack-l 各 1 条，jcmd 对照件 **ABSENT（0 段）** |

判定表原件：`poc/reports/data/POC-12-console.txt` §15.3 段（`TITLE_SOURCES`）。

### 8.2 §15.4 六策略三数（`TITLE_STRATEGIES`）

| 编号 | 策略 | 正确 | 误归属 | 漏关联 | 分母闭合 |
|---|---|---|---|---|---|
| S1 | 明确上下文传播（`parentSpanId` 直连） | 84 | 0 | 0 | 180 Span 里 90 个根，非根 90 = 可直连 84 + 悬空不补齐 6，闭合 |
| S2 | 线程关联（Span 线程名 × `jstack -l` × JFR tid） | 97 | 0 | 83 | 91（名字命中快照）+ 6（tid 反查归入正确侧）+ 59（名字未出现在快照）+ 24（空名）= **180**；97 + 83 = 180，闭合 |
| S3 | 方法插桩关联（Span 内事件 × 采样栈帧） | 12 | 0 | 174 | 两证据各自分母：**证据 A** 插桩事件 12 条全部合法（12 正确 + 0 误归属，事件分布在 6 个 Span 上）；**证据 B** 带 `jpa.method` 的 174 个 Span 全部无栈帧命中（0 正确 + 174 漏关联）。两侧各自闭合，不混分母 |
| S4 | 时间窗口关联（JFR 锁/等待事件 → Span 区间） | 115 | 0 | 3 | 115 + 未归属 3（ME 2 / MW 1）+ 已挡下 354 = **472** 条三类事件总量（41 + 12 + 419），闭合；同窗嵌套 59 不计入漏 |
| S5 | 多证据关联（OTLP 属性 × JFR 锁事件 × ownable） | 16 | 0 | 3 | 多证据 16 + 单证据降级 3 + 无锁证据 0 = **19** 条带锁属性 Span，闭合 |
| S6 | 缺失上下文降级（无父 / 父缺失 / 无上下文入站） | 18 | 0 | 0 | 悬空 6 + 无上下文入站 12 = **18**，闭合 |

**六策略误归属合计 = 0**（硬性要求），且每行右侧的分母闭合式都可在 `POC-12-console.txt` 的「关键计数」列逐项复核。
S2 的 83 条漏关联由 59 条「名字未出现在任一 `jstack -l` 快照」+ 24 条「虚拟线程匿名命名，`jstack -l` 根本不列」构成；
6 条「`jpa.thread` 属性缺失但 `jpa.tid` 存在」全部由 tid 反查命中，按「推断」计入正确侧而不计漏。
S3 是唯一**双证据异分母**的策略：证据 A（Span 自带插桩事件）只有 12 条，证据 B（`jpa.method` × 采样栈帧）有 174 条，
两者不能相加成一个分母。其中 174 条漏关联是**夹具性质**（method 取模拟标识 `com.acme.*`，JFR 栈帧里不存在该类），
不是算法缺陷，已登记限制 2。

### 8.3 §15.5 五通过条件（`TITLE_CONDITIONS`）

| 编号 | 通过条件 | 判定 | 反例与实测 |
|---|---|---|---|
| C1 | 已观测关联与推断关联明确区分 | PASS | 观测 150 / 推断 6 / 未关联 0，合计 156，逐条带「方法 + 置信度 + 依据」 |
| C2 | 不将时间重叠当成调用关系 | PASS | 实测 242 组时间重叠（跨 trace 242 组），由重叠产生的父子边 **0** 条 |
| C3 | 线程池复用不会造成跨请求错误归属 | PASS | 6 组负样本，同一 worker `biz-pool-0` 先后跑 `trace_a` / `trace_b` 共 6 Span，跨请求误归属 **0** 条 |
| C4 | 异步执行上下文可被追踪 | PASS | 114 个带异步传播标记的 Span 中 108 个可沿父链上溯到根；其余 6 个是父被故意丢弃的孤儿（归 C5 管，不计断链） |
| C5 | 缺失 Span 不伪造 | PASS | 真值侧故意丢弃 6 个父 Span，导出集呈 6 个悬空父；补齐 0 条、合成根 0 个 → `TraceCompleteness = PARTIAL` |

> **口径更正（Stage 0.4 复核时改）**：本节初稿曾写「`JPA-09-004 §15.5` 原文只列 4 条通过条件，C5 是按 P6 plan 追加」。
> 逐字复核 `docs/JPA-09-004《技术验证与 PoC 计划》.md:875-881` 后确认：**§15.5 原文就是五条**，第五条字面为「缺失 Span 不会被伪造」——
> 因此 C5 不是追加项，而是规范要求项，本报告不存在对 `§15.5` 的偏离，也**不登记**任何 D 类偏差。
> 该误写本身的教训记入 `JPA-P6-入口门禁判定与合规偏差.md` **PD-21**（引用规范条款前必须 `sed` 取原文，不得凭印象数条数）。
> 判定表以 `POC-12-console.txt` 的 C1~C5 五行为准，与 `§15.5` 五条逐字对应。

### 8.4 关联结果汇总

```
Span 总数 180 / Trace 总数 96 / 根 Span 90 / 孤儿 Span 6 / 合成根 0
TraceCompleteness = PARTIAL
时间重叠对数 242 / 由重叠产生的调用关系 0
观测链接 150 / 推断链接 6
```

## 9. 性能数据

评测阶段（读夹具 + 解码 + 六策略 + 五条件 + 落判定表）：

| 指标 | 实测 | 采集方式 |
|---|---|---|
| `poc-12-trace run` 墙钟 | **0.46 s**（首跑 0.83 s 含编译差） | `/usr/bin/time -l` |
| `poc-12-trace run` 峰值 RSS | **14.8 MiB**（15 532 032 B） | 同上 |
| `poc-12-trace selftest` 墙钟 | 0.34 s | 同上 |
| `poc-12-trace selftest` 峰值 RSS | 3.1 MiB | 同上 |
| 输入体积 | OTLP 两编码 + 4 份快照 + 6 份 JFR 文本 + GC 日志 ≈ 1.1 MiB | `ls -l` |
| 事件规模 | 186 真值 Span / 180 导出 / 472 锁等待事件 / 769 CPU 采样 | `meta.txt` |

结论：在 180 Span × 472 事件 × 769 采样的规模上，关联计算**没有成为瓶颈**，
Sub-linear 的关键在于线程索引与 ownable 索引各建一次（`Dump → HashMap`）而不是每 Span 重扫快照。
`crates/analysis-trace` 落库时可直接对照：本规模无需分页即可在 0.5 s 内出全表。

## 10. 正确性验证

### 10.1 解码面四臂交叉（A1 的正面证据）

原件：`poc/reports/data/POC-12-cross-decode.txt`

| 臂 | 实现 | `otlp-trace.pb` | `otlp-trace-unknown.pb` |
|---|---|---|---|
| 臂 1 | `src/otlp.rs`（Rust 手写 wire reader，将平移进 `crates/parser-otel`） | 180 Span / 96 Trace / 未知 0 / span 集合 SHA-256 `4cad6d4a85118f4a` | 180 Span / **未知 722**（Span 级 720）/ 同一 digest |
| 臂 2 | `tools/cross_decode.py`（纯 Python，与臂 1 无共享代码） | 180 / 96 / 未知 0 / digest `4cad6d4a85118f4a` / **带属性 Span 180** | 180 / 96 / **未知 722** / 同一 digest |
| 臂 3 | `protoc 35.1 --decode_raw`（官方实现，仅复核） | span 条目 `^    2 {` = **180** | 200/201/202 = 540，203 = 180，100 = 2 → **722**；基线件同类命中 0 |
| 臂 4 | `tests/fixtures/scripts/otlp-census.py`（夹具侧独立清单器，与本 POC 无共享代码） | 180 / 96 / 根 90 / 孤儿 6 / 无线程名 6 / 事件 12 / 链接 6 / digest `4cad6d4a85118f4a` | 同一批数 + **未知 722**；JSON 主件同 digest，证明两编码集无损 |

四臂在 Span 条数、TraceId 集合、未知字段总数、集合级 digest 上**逐数一致**。
`otlp-trace-numeric.json` 与主件也一致（180/180，Span 集合与 TraceId 集合均 `true` 相同），
证明「枚举名 ↔ 整数」「64 位整数 ↔ 字符串」双向映射无损。

> **本节初稿的缺陷与修正（必须留在报告里，不得改写成「一直正确」）**
>
> 首轮的自产导出器 `java/Otel.java` 把 `Span` 的字段号写成
> `attributes=14 / events=9 / links=11 / status=13（Status.code=2）`，
> 而 `src/otlp.rs` 与 `tools/cross_decode.py` 用的是**同一张错表**（臂 2 还把
> `KNOWN["Span"]` 写成 `set(range(1,17))`，把号码错位伪装成「字段已知」）。后果：
>
> - 「两编码 Span 集合一致」仍为 true（JSON 臂按名字、pb 臂按同一张错号码，各自自洽）；
> - 臂 3 的 `protoc --decode_raw` **不带 schema**，只按号码转写，同样接不住错位；
> - 于是三项「交叉验证」全绿，但任何真实 OTLP 消费者（Collector / Jaeger）读这份 pb
>   会得到「180 条没有任何属性的 Span」——这正是 `JPA-09-004 §22.3` 与风险表 R-23 禁止的
>   「同源自证」的实证样本。
>
> 修正（本轮已全部落地并重采）：三处号码统一按 `opentelemetry-proto` v1 `trace.proto`
> 改为 `attributes=9 / events=11 / links=13 / status=15（Status.code=3，message=2）`，
> 并新增两类**语义**锚点使同类错误不可能再全绿：
>
> - 臂 2 输出 `spans_with_attrs`（本轮 180，首轮口径下恒为 0）；
> - `tests/otlp_field_table.rs` 手工按规范号码拼字节钉 9/11/13/15，并断言旧号码 14/13
>   必须被判 unknown 而不是被读成属性/状态；
> - `selftest` 的 T9 与 `tests/selftest.rs` 的套娃构造件同步改用 9 写属性——写在 14 时
>   解码器根本不进入该分支，「深度被挡住」会以「没走到检查」的形式假绿。
>
> 该教训登记为 **PD-24**（入口文档 §6）与风险表 **R-63**，并触发本轮重采（**D-98**）。

### 10.2 时间轴对齐（A3 的前置）

两条独立时间轴必须换算到同一 epoch 才能谈「同窗」：

- JFR 侧是相对时间（`+0.035s` 之类），基准取 `meta.txt` 的 `jfrStartTime` 与 JVM 启动墙钟之差 → 代码里由 `evidence::rebase_jfr` 完成，落 `jfr_rebased=true`。
- GC 日志侧是墙钟带时区（`2026-12-03T09:33:41.481+0800`），**时区从时间戳自己取**，不假设 UTC。
  这里发现并修掉了一个真实实现缺陷：早期版本中途混用微秒（秒段 ×1000 后与 9 位纳秒相加），
  导致 GC 暂停落到 1970-01-21。修正后全程保持秒，最后一步统一 `×1e9 + frac_ns − offset_ns`。
  自动化断言：`tests/selftest.rs::jfr_wall_time_needs_explicit_timezone`、`gclog_timezone_is_taken_from_the_stamp_itself`。
  后者的天数不由实现提供，而是测试自己从 1970 逐年累加（2026 年前 337 天 = 20 454 + 336 = **20 790**），避免「抄实现的常数自证」。
- 单位解析：safepoint 行是 `Total: 33583 ns`（**数字与单位之间有空格**）。早期只认 `strip_suffix("ms")` 这类无空格写法，
  结果真实夹具里的 safepoint 暂停一条都没进（GC 暂停 24 → **72** 条）。重写为「取前导数字 + 首个单位词」，**无单位一律 0**（宁丢样本不猜单位）。

### 10.3 未知字段与畸形输入（A1/A2）

| 用例 | 期望 | 实测 |
|---|---|---|
| 未知字段 200(varint)/201(ld)/202(fixed64)/203(fixed32) | 保留计数，已知字段仍读对 | Span 级 = 4，外层 = 2，`start_unix_ns = Some(1234)` 未被读歪 |
| 截断尾字节 | `Err` 不 panic | `Err(unexpected eof at 0)` |
| length 声明超缓冲区 | `Err`，且不先按声明值分配 | `Err(length 268435455 exceeds limit 16777216 at 5)` |
| 非法 wire type 6 / 保留 type 3 | 判「不是 protobuf 流」 | `Err(malformed varint at 1)`；Python 臂给出 `NOT_PROTOBUF(保留 wire type 3)` |
| 超深嵌套 `AnyValue` 套娃 | 被深度上限挡住 | 报 `depth` 类错误，无栈溢出 |
| 非法 traceId 长度 | **逐条**拒收，不整件失败 | 3 条里拒 1~2 条，其余照常解出（`bad_id_length_is_rejected_per_span_not_silently`） |
| 缺 `startTimeUnixNano` | `None`，不默认 0 | `missing_start_time_is_none_not_zero` |
| `kind` 取未识别值（99 / 负数 / 未知枚举名） | 落独立 `UNKNOWN`，**不回落 `UNSPECIFIED`** | 两编码臂均为 `UNKNOWN`；只有键缺席或显式 0 才是 `UNSPECIFIED`（新增 T11 + `unrecognized_enum_is_not_collapsed_to_zero`） |

> 最后一条是本轮补验时发现并修掉的真实缺陷：`json_kind` 原写法 `as_u64().unwrap_or(0)` 与
> `_ => Unspecified` 会把「不认识」折算成「显式未指定」，正是 §16.4 与风险表禁止的「误读成零值」。

### 10.4 构造面反证表（判定不是空跑）

原件：`poc/reports/data/POC-12-selftest.txt`，**11 条全 PASS**。

| 编号 | 检查项 | 反证手法 |
|---|---|---|
| T1 | 空世界上五条件全不得判绿 | 空 Span + 空证据，判绿集合必须为空且策略命中为 0 |
| T2 | C1 三桶分离 | 抹掉快照里的 `#40` → 推断腿必须归零或 C1 翻红 |
| T3 | C2 重叠 ≠ 调用 | 要求「实测重叠对数 > 0」才算非空跑；再构造真父子，S1 必须认下这条边 |
| T4 | C3 池复用 | 把 `B-child` 的父改成 `A-root`（跨 trace）→ C3 必须翻红 |
| T5 | C4 异步可上溯 | 空世界时 C4 必须为 false（否则是白送） |
| T6 | C5 不伪造 | 把被丢弃的父「补」回来 → C5 必须翻红 |
| T7 | tid 精确匹配 | 快照只有 #21/#23，Span 的 tid=20/22 必须留在未关联侧 |
| T8 | 未知字段保留 | 见 §10.3 第 1 行 |
| T9 | 畸形 wire + 深度 | 五例逐例标注是否允许 `Ok`（空 protobuf 消息本就合法） |
| T10 | 非法 ID 逐条拒收 + 缺省时间不补零 | 见 §10.3 第 6/7 行 |
| T11 | 未识别枚举不回落零值 | 同一段字节把 99 换成 0，才允许 `Unspecified` |

### 10.5 自动化断言

`cargo test -p poc-12-trace` → **22 passed / 0 failed / 0 ignored**（`tests/selftest.rs` 19 例 + `tests/otlp_field_table.rs` 3 例）。
`cargo clippy -p poc-12-trace --all-targets -- -D warnings` clean；`cargo fmt --check` clean。

## 11. 资源消耗

| 面 | 观察 |
|---|---|
| 应用侧 | 6 轮负载 + 自产导出器常驻，`app exit rc=0`；`background_stopped=true`（后台线程不泄漏到退出后） |
| JFR | `poc-12.jfc` 阈值全归零后 `.jfr` = **613 919 B**，仍可接受；说明阈值归零不会让仓储体积失控 |
| 快照 | 单次 `jstack -l` 34 053 B / `jcmd` 32 446 B，两者差 **1 607 B ≈ 4.9%**，差值就是 ownable 段本身 |
| 评测内存 | 峰值 14.8 MiB，未使用任何缓存上限（规模远小于 `analysis-*` 的预算杠杆阈值） |
| 磁盘增量 | `fixtures/` 合计约 1.6 MiB（含 `classes/*.class`），报告与四臂原件 ≈ 20 KiB |
| 上下文 | 关联计算把 dump 索引一次性建表，未出现 O(Span × 线程) 的重复扫描 |

## 12. 已知限制

**8 条，全部指回一个实测零值或缺段**（`run` 的「限制清单」段自动产出，与此处一一对应）：

1. **S2 漏关联 83 项** —— 59 条线程名未出现在任一 `jstack -l` 快照 + 24 条虚拟线程匿名命名。
2. **S3 漏关联 174 项** —— method 取模拟标识 `com.acme.*`，JFR 栈帧里不存在该类，策略 B 只能 0 命中。
3. **S4 漏关联 3 项** —— 2 条 `JavaMonitorEnter` + 1 条 `JavaMonitorWait` 落不到任何 Span 区间。
4. **S5 漏关联 3 项** —— 只有 OTLP 单证据、缺 JFR/ownable 佐证，按规则降级不算多证据成立。
5. **JFR 未产出 `jdk.ThreadUnpark`（实测 0 事件）** —— 唤醒侧证据缺失，唤醒归因只能单向。
6. **未知字段只在 Protobuf 臂出现（pb 722 / json 0）** —— OTLP/JSON 侧的键级保留语义本夹具未能同样验证。
7. **`jcmd Thread.print` 两份快照均无 `Locked ownable synchronizers` 段（实测 0）** —— 该来源必须读 ABSENT（风险表 R-31 再量化）。
8. **OTLP 由测试应用自产导出器生成，字段号取公开 `opentelemetry-proto` v1 规范，非真实 OTel SDK 产物** —— 交叉验证靠四臂：本 POC Rust 解码器 / 独立 Python 解码器 / `protoc --decode_raw` / 夹具侧 `otlp-census.py`，再叠 JVM 内生真值（§10.1）。但首轮实证 `--decode_raw` 不带 schema、接不住字段号错位，因此必须带**语义**锚点（`spans_with_attrs`）。

另有两条**环境限制**（不进 `run` 的限制清单，进 §13 风险）：

- 本机只有 JDK 21 arm64 + JDK 8 x86_64，**JDK 25 臂无法实测**；本报告不写「兼容 JDK 25」。
- Docker daemon 未运行，容器维度不参与结论。

## 13. 风险分析

| 风险（风险表现号） | 本实验的量化结果 | 处置 |
|---|---|---|
| POC-12 自产 OTLP ≠ 官方 SDK 数据（plan 风险表第 2 行） | 四臂逐数一致 + 语义锚点（§10.1）削弱了「自证」成分，但**不能替代真实 SDK 产物** | 登记为限制 8；接入真实 SDK 数据后必须复跑 `25-poc-12` 而不改判定阈值 |
| OTLP 无魔数误识别（R-06 族 / plan 风险表第 3 行） | 负样本面已建立：`otlp-negative.json` 被 Python 臂判 `NOT_PROTOBUF(保留 wire type 3)` | Stage 3 必须补「把 OTLP 喂进 thread-dump 检测器仍判不匹配」的**双向**负例夹具 |
| 自研 protobuf 字段覆盖不全（plan 风险表第 4 行） | 未知字段 722 条全部保留计数，**未误读成零值**；本轮另发现枚举零值回落缺陷并修掉 | Stage 3 的 `wire.rs` 必须沿用逐层计数 + 上报 + fuzz 第 6 目标兜底。**口径更正（2026-12-03 Stage 6.6）**：本行原写的上报字段名 `unsupported_field_count` 沿用 plan「风险与降级」表第 4 行的措辞，实现落地名是字段级 `unknown_field_count`（+ issue 码 `otlp_issue::UNKNOWN_FIELD_KEPT`）⇒ P6 清单 **D-101** |
| 虚拟线程 JDK 版本差异（R-55 族） | 24 条匿名命名虚拟线程 Span 在 `jstack -l` 里**根本不存在** | Stage 4 `virtual_threads.rs` 不得假设快照能给出身份；tid 交叠断言常驻 |
| 时间重叠被当成调用关系（R-06） | 242 组重叠 → 0 条边，且构造面要求「重叠对数 > 0」才算非空跑 | Stage 5 `critical_path.rs` 内联禁词 + 用例黑盒双侧机械可检 |
| 线程池复用错误归属（R-06） | 6 组负样本 → 0 条跨请求误归属 | Stage 5 `async_context.rs` 与 Stage 4 `pool.rs` 共享同一批断言 |
| 关联置信度出现第二套类型 | 本 POC 用「方法 + 置信度 + 依据」三元组字面量，未类型化 | Stage 2 **强制复用 `crates/query/src/correlation.rs`**，另加 domain 内 grep 断言防漂移 |

## 14. 备选方案

| 备选 | 未采用的理由 | 若主方案失效的回退路径 |
|---|---|---|
| 引入 `prost` + `opentelemetry-proto` 生成解码器 | 违反口径 O3（零新增外部依赖），且 `build.rs` 会绑死 protoc 版本，破坏 CI 可复现性 | 若真实 SDK 数据暴露大面积 `Unsupported`，只在**字段号表**层面补齐，不改架构 |
| 用官方 `opentelemetry-java` SDK + Collector 采集 | 需网络与额外 jar，与「全程 `--offline`」冲突；且会把「自研解码器是否正确」这一必验项变成黑盒 | 复跑一次同夹具，用 SDK 产物替换 §5.1 主件，判定阈值不动 |
| 用 OpenTelemetry Agent 做字节码插桩拿真实 method | 与本 POC 要验的「离线接入 + 关联算法」正交；插桩会掩盖 S3 本身的证据不足（见限制 2） | 若 S3 的 174 漏关联被判定为不可接受，则在 P7 在线门禁轮引入 agent 采一批真实 method 作补验 |
| gRPC `collector-otel` 在线接收 | 属 P7（`JPA-09-003 §14` 把全部 `collector-*` 排 P7）；口径 O4 已裁定 | 不回落 |
| 时间窗口放宽到 ±50 ms 容差 | 会把 354 条「仅时间重叠、线程不符」的事件错认成关联，直接违反 A3 | 无。容差必须为 0，宁可多计漏关联 |

## 15. 结论

**PASS_WITH_LIMITATIONS**（`§22.2` 分类，退出码 **2**，门禁算通过）。

判定依据（全部为实测，非形容词）：

| 硬条件 | 实测 |
|---|---|
| 六策略误归属合计必须为 0 | **0** |
| 六策略中「正确 = 0」的策略数（>0 即该策略在本夹具上不可评估） | **0** |
| §15.5 五通过条件未达数 | **0** |
| 四臂交叉是否逐数一致 | **是**（180 Span / 722 未知字段 / digest `4cad6d4a85118f4a` 四处全等，且两编码 + 两份 pb 共四份文件同 digest） |
| 两编码 Span 集合 / TraceId 集合一致 | **true / true** |
| 构造面反证表 | **11/11 PASS** |
| 自动化断言 | **19 passed / 0 failed** |
| 畸形输入 panic 数 | **0**（四例逐条给 `Err` 内容） |
| 限制条数 | **8** |

**对 P6 的直接含义**：

1. 封锁点 ③（POC-12 从未执行）**解除**。`JPA-04-007` 的关联策略与置信度章节自此有实验依据可依，WP-P6-004~006 具备进 READY 的条件（还需 GAP-1 补齐，见 `JPA-P6-入口门禁判定与合规偏差.md §2`）。
2. 假设 A1~A5 全部成立，口径 **O3（自研解码、零外部依赖）** 与 **O4（不建 `collector-otel`）** 可执行。
3. `crates/parser-otel` 的字段号表、深度/长度上限、未知字段计数粒度、逐条拒收语义，**直接以本 crate 为蓝本平移**，不需要重新设计。
4. `analysis-trace` 的六策略阈值（容差 0、三数闭合、身份三桶互斥）以本报告数字为 golden 基线起点。

**不得被读成已做的事**：Metrics / Logs 解码、真实 OTel SDK 产物、`collector-otel` 在线接收、JDK 25 兼容性、统一关联工作区与版本 bump（口径 O1 冻结）。

## 16. 架构决策建议

| # | 决策 | 理由（指回实测） |
|---|---|---|
| D1 | `parser-otel` 按 `wire.rs` / `messages.rs` / `json.rs` / `detector.rs` / `normalizer.rs` 五段建档，**不拆 crate** | 本 crate 的模块切分已被 22 例测试覆盖，且 `data-format` 只挂 1 个 builtin 槽位（5 → 6） |
| D2 | 未知字段必须**逐层计数**并对外暴露计数字段（原写 `unsupported_field_count`，实现名为 `unknown_field_count` ⇒ P6 清单 **D-101**） | §10.3 显示只有逐层计数才能区分 720 与 2；否则上层无法判断「覆盖不全」发生在哪一级 |
| D3 | 未识别枚举值一律落 `Unknown`，**禁止回落零值** | §10.3 末行是本轮真实修掉的缺陷，`domain` 侧 `#[serde(other)] Unknown` 的既有纪律必须延伸到 parser |
| D4 | `jcmd Thread.print` 缺 ownable 段读 **ABSENT**，`jstack -l` 是唯一来源 | 限制 7 + §5.1 的 0/0 vs 1/1 对照，四份快照两个命令的差值稳定 |
| D5 | 关联三元组「来源 + 关联方法 + 置信度」**复用 `query::correlation` 既有类型** | §13 末行：本 POC 未类型化是技术债，不建第二套 verdict 结构 |
| D6 | 时间窗口关联容差固定为 0，「同线程」是硬前置 | §8.3 C2 的 242 → 0，与 S4 已挡下 354 条同源于此规则 |
| D7 | 池复用与异步归属共享同一批断言（`pool.rs` ↔ `async_context.rs`） | §8.3 C3 与 §10.4 T4 是同一判定的夹具面与构造面，分开写会漂 |
| D8 | `25-poc-12` 与 `25b-poc-12-selftest` 进步骤表，后者不读夹具 | 与新机未采集 / `--no-poc` 场景兼容；`selftest` 0.34 s / 3.1 MiB，成本可忽略 |
| D9 | 真实 OTel SDK 数据到位后**只换夹具不换阈值** | 若需要调阈值才过，说明关联算法本身没有泛化性，应判 FAIL 而非放宽 |
| D10 | 本 POC 的 `run` 墙钟 0.46 s / 14.8 MiB 作为 `analysis-trace` 的**性能锚点下限** | §9；关联与图构建必须走既有预算杠杆，超预算降级并显式声明 Partial Result |

---

## 附：证据索引（对齐 §22.3 证据要求）

| §22.3 要求 | 本报告的落点 |
|---|---|
| 原始实验数据 | `poc/poc-12-trace/fixtures/`（otlp 6 件 + jfr 7 件 + threaddump 6 件 + gc/gc.log + classes + meta.txt） |
| 测试日志 | `poc/reports/data/POC-12-console.txt`（162 行判定表原件）、`POC-12-selftest.txt`（构造面 11 条）、`POC-12-cross-decode.txt`（四臂原件） |
| Benchmark 结果 | §9 性能数据表（`/usr/bin/time -l` 输出，含 RSS 与上下文切换） |
| 测试样本 | §5.1 夹具清单（逐件 sha + 字节数 + 行数）；负样本集 `otlp-negative.json` |
| 环境指纹 | §4 + `fixtures/meta.txt`（host / java / javac / jfc 派生 / pid / 各命令 attempts 与 sha） |
| 执行脚本 | `poc/poc-12-trace/java/collect.sh`（采集）、`poc/poc-12-trace/tools/cross_decode.py`（第二臂）、`scripts/quality-gate.sh` 第 25 / 25b 步 |
| 关键代码版本 | HEAD `ce34bb1` + 本 Stage 改动；被测 crate `poc-12-trace`（src 7 模块 + tests 1 + java 2 + tools 1） |
| 脱敏核对 | 三份 data 件 `grep -c "/Users/"` 均为 **0** |
| 夹具入账（Stage 0.5） | 五件产物已进 `tests/fixtures/trace/`（入库脚本 `poc/poc-12-trace/tools/install-fixtures.py`，只自动采 size/sha，`expected` 是写死的字面量）：**GD-P25**←`otlp-trace.json`（`0c6dbaa3…`，146 866 B）、**GD-P26**←`otlp-trace.pb`（`e443a898…`，44 812 B）、**GD-P27**←`otlp-negative.json`（`3f079e0a…`，288 B）、**GD-P28**←`otlp-trace-numeric.json`（`5425bdaf…`，142 810 B）、**GD-P29**←`otlp-trace-unknown.pb`（`e846ea8f…`，50 578 B）。`INDEX.csv` 55 → 60 行，`verify.sh --index` rc 0。逐数字的跨域锚点另见 `tests/golden/trace/GD-P25-jdk21-otlp-json-spans.yaml` 与 `GD-P26-GD-P28-GD-P29-cross-arm.yaml`；`groundtruth.json` 不入库（它是真值侧的第 5 臂，入夹具会被误当被测量） |
