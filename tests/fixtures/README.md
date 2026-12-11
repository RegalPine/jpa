# Golden Dataset v1 —— 测试样本库

本目录是 JPA 的**版本化真实 JVM 数据样本库**（Golden Dataset v1）。

规范依据：

- **JPA-09-003 §10.3**：真实 JVM 数据样本必须版本化管理，每个样本需记录 JDK 版本 / JVM 发行版 / OS / 采集工具 / 数据来源 / 预期结果 / 数据许可和脱敏说明（七项，缺一不得入库）。
- **JPA-08-004 §5.2**：数据集必须记录编号 / 版本 / 来源 / 生成工具 / 生成参数 / 文件大小 / 记录数量 / 结构特征 / 数据质量 / 授权和脱敏状态（十项）。
- **JPA-08-004 §5.3**：Golden Dataset 必须版本化，**不得随意覆盖历史版本**。
- **JPA-08-001 §24.2 / §25 FV-005**：必须建立人工可验证的可信验证基准。
- **JPA-09-005 §3.1（P0 交付物）**：建立 Golden Dataset 仓库并登记上述说明。

## 1. 目录约定

```
tests/
├── fixtures/
│   ├── README.md                     # 本文件
│   ├── INDEX.csv                     # 样本总登记表（唯一入口，脚本追加）
│   ├── TEMPLATE.meta.yaml            # 单样本元数据模板（JPA-09-003 §10.3 七项 + JPA-08-004 §5.2 十项）
│   ├── workload/                     # 可控 JVM 工作负载源码（样本的「来源程序」）
│   │   └── FixedWorkload.java
│   ├── scripts/
│   │   ├── collect-jdk21.sh          # 首批 JDK 21 样本采集脚本（可重复执行）
│   │   ├── collect-gc-variants.sh    # GD-V 段：GC Log 版本 × 收集器矩阵采集
│   │   └── verify.sh                 # 完整性校验（sha256 + 预期结果断言）
│   ├── jfr/                          # DS-JFR
│   │   └── GD-001-jdk21-darwin-arm64-baseline/
│   │       ├── meta.yaml
│   │       └── raw/recording.jfr
│   ├── gclog/                        # DS-GCLOG
│   │   └── GD-002-jdk21-darwin-arm64-baseline/
│   │       ├── meta.yaml
│   │       └── raw/gc.log
│   ├── threaddump/                   # DS-THREAD
│   │   └── GD-003-jdk21-darwin-arm64-baseline/
│   │       ├── meta.yaml
│   │       └── raw/thread-dump.txt
│   ├── trace/                        # DS-TRACE
│   │   ├── GD-P20-synthetic-otlp-spans.json        # synthetic，非采集
│   │   └── GD-P20-synthetic-otlp-spans.meta.yaml   # 同级 meta（单文件样本无需 raw/ 目录）
│   ├── hprof/                        # DS-HPROF（本轮仅占位，见 §4）
│   └── profile/                      # DS-PROFILE / DS-METHOD（占位）
└── golden/                           # 期望输出基线（解析/分析结果快照），与 raw 分离存放
```

命名规则：`GD-{三位序号}-{jdk}-{os}-{arch}-{特征}`，其中 `{os}-{arch}` 直接取自 `uname -s`/`uname -m` 的小写形式（本机为 `darwin-arm64`）。特征位首批统一为 `baseline`（正常负载），后续按故障场景扩展（`oom` / `deadlock` / `longpause` / `levict` / `virtual-threads` 等）。

**编号段划分**（同一文件不得属于两个段）：

| 段 | 含义 | 产生方式 |
|---|---|---|
| `GD-0xx` | 混合基线三件套（一份负载同时带 CPU/GC/锁） | `tests/fixtures/scripts/collect-jdk21.sh` |
| `GD-P1x` | 占位（`PLANNED`，尚未采集） | 无 |
| `GD-P2x` | **synthetic**（手写，验证数据模型能否承载某种语义） | `scripts/gen-synthetic-events.py` 等 |
| `GD-S<nn>` | **P3 单现象场景**（GD-S01~S10，每场景只放大一类问题） | `tests/fixtures/scripts/collect-scenarios.sh` |
| `GD-V<n>` | **P3 GC Log 版本 × 收集器矩阵**（GD-V1~V6，真实采集非 synthetic，见 §4.6） | `tests/fixtures/scripts/collect-gc-variants.sh` |

## 2. 入库流程

1. 新增样本必须**通过 `scripts/` 下的脚本采集**，禁止手工粘贴伪造数据。
2. 采集后由脚本生成 `meta.yaml`（含 sha256、大小、行数/记录数），并**追加一行到 `INDEX.csv`**。
3. `expected` 字段必须是**可机器断言**的条件（表达式形式），由 `tests/fixtures/scripts/verify.sh` 执行；未通过断言的样本状态只能标 `QUARANTINE`。
   `GD-S` 段额外要求：样本目录必须自带 `expected.yaml`（由采集脚本从
   `workload/MvpWorkload.expected.yaml` **原样拆出**）——只有结构计数而没有
   「故意制造了什么 / 分析必须得出什么 / 不得得出什么」的样本，按 JPA-09-002 §16.3
   不得 ACCEPTED。
4. 任何已入库样本**不得覆盖**：需修改时新建编号（如 `GD-001` → `GD-004`），旧样本转为 `DEPRECATED` 并在 `INDEX.csv` 保留。
5. 样本文件一律放在 `raw/`，期望输出快照放在 `tests/golden/{GD 编号}/`；单文件纯文本样本（如 `GD-P20` 的 JSON）可直置于类型目录根部，配同级 `*.meta.yaml`。
6. **唯一允许的例外**：`GD-P2x` 段（当前只有 `GD-P20`）是为验证**数据模型能否承载某种语义**而手写的 synthetic 样本，
   不来自任何采集。例外条件三条，缺一即不得入库：
   (a) `meta.yaml` 的 `quality` 必须为 `RAW`，不得标 `GOLDEN`/`VERIFIED`；
   (b) 编号走 `GD-P2x` 段并在 `INDEX.csv`、`meta.yaml`、样本文件头部三处同时声明 `synthetic`/`self-generated`；
   (c) 只允许作为**模型可行性与负样本载体**，禁止作为任何解析器/分析器的正确性验收依据（验收只用真实采集样本）。

## 3. 许可与脱敏

| 项 | 规则 |
|---|---|
| 来源程序许可 | 本目录 `workload/` 下的自研程序：BSD-3-Clause（随仓库 `LICENSE`）；`source=self-generated` |
| 采集运行时许可 | 首批样本实际使用 **Homebrew OpenJDK 21.0.2（HotSpot, aarch64）**；Temurin 21 到位后可作为第二供应商样本（新编号，不覆盖 GD-001~003）。两家均为 GNU GPL v2 with Classpath Exception；仅记录版本号，不附带 JDK 二进制 |
| 数据内容许可 | 自研负载产生的诊断文件，权利归本项目，标记 `license=self-generated` |
| 脱敏要求 | 入库前必须替换或移除：用户名、绝对路径中的用户目录、主机名、IP、环境变量、`-D` 参数中的密钥。`collect-jdk21.sh` 无条件执行脱敏与入库前扫描（无关闭开关），具体手段见 §4 |
| 真实生产数据 | **禁止**直接进入本目录；需先经 JPA-05-007/008 的授权与脱敏流程，落入 `tests/fixtures/ext/`（本目录不跟踪） |
| 开源样本 | 引用第三方样本时必须填写 `source_upstream`（URL + commit + 许可），并确认许可允许再分发 |

## 4. 首批样本（JDK 21）

| 编号 | 类型 | 用途 | 采集工具 |
|---|---|---|---|
| GD-001 | DS-JFR | JFR 解析/事件聚合基线，POC-03 输入 | JDK 21 `jdk.JFRRecorder`（`-XX:StartFlightRecording=settings=profile`） |
| GD-002 | DS-GCLOG | unified GC Log 解析与时间序列基线，POC-05 输入 | JDK 21 `-Xlog:gc*,gc+age=trace,safepoint:file=...:time,uptime,level,tags` |
| GD-003 | DS-THREAD | Thread Dump 线程/锁分析基线，POC-11 输入 | JDK 21 `jcmd <pid> Thread.print -l` |
| **GD-P20** | DS-TRACE | **synthetic** OTLP Span，POC-06 统一事件模型的 TRACE_SPAN 可行性验证 | 无（本项目手写，非采集） |
| **GD-P21** | DS-GCLOG | **synthetic** GC Log，列式写入基准与端到端精确对账（P2 §10） | 无（`scripts/gen-synthetic-events.py` 生成） |
| **GD-S01~S10** | DS-JFR / DS-GCLOG / DS-THREAD | P3 分析验收的**已知答案**场景对账（见 §4.4） | JDK 21 `jfr` + `-Xlog:gc*,safepoint` + `jcmd Thread.print -l` **与** `jstack -l` 并采 |

三份样本由**同一次 `FixedWorkload` 运行**产生（`duration=30s`、`workers=6`、`seed=20260101`），确保时间相关性与跨源一致性（JFR 中的 GC 事件应与 GC Log 对齐，线程名集合应与 Thread Dump 对齐），为后续 DS-MIXED 多源关联留出基础。

实际采集结果（2026-11-28，macOS 26.6.2 / Apple M1 / arm64，Homebrew OpenJDK 21.0.2）：

| 编号 | 文件 | 大小 | 关键结构事实 |
|---|---|---|---|
| GD-001 | `raw/recording.jfr` | 651,633 B | JFR chunk v2.1；1 chunk；`jdk.GarbageCollection` 11；`jdk.ExecutionSample` 284；`jdk.CPULoad` 28；事件总数 18,666 |
| GD-002 | `raw/gc.log` | 38,403 B | 327 行均为 unified 格式（`[ISO 时间][uptime][level][tags]`）；26 次 Pause；31 行 safepoint；G1 + `MaxGCPauseMillis=50` |
| GD-003 | `raw/thread-dump.txt` | 24,346 B | 44 个线程；34 行 `Thread.State`；RUNNABLE 9 / WAITING 10 / TIMED_WAITING 13 / **BLOCKED 2**；21 行锁记录（`locked` / `waiting to lock` / `parking`）；11 个 `workload-*` |

负载侧确定性输出（供预期结果引用）：`WORKLOAD-SUMMARY|iterations=16880|bytes=1106247680|checksum=-8962123915740838052|workers=6`。

脱敏与个人信息控制：因 JFR 二进制**不可事后重写**（字符串带长度前缀，替换会破坏 chunk），采用“源头洁净”策略：在 `/tmp` 下以相对路径采集、`env -i` 只注入中性环境变量（`HOME=/home/jpa-fixture` 等）、关闭 `jdk.SystemProcess`。入库前对 3 份样本 × 3 个模式（用户名 / `$HOME` / `/Users/`）做 `grep -F` 断言，均 PASS。

尚未建立的类别（`hprof/`、`profile/`）：小型/中大型 HPROF、CPU Profile、Wall-clock Profile、长时间 JFR、大规模 Trace、方法调用事件按 JPA-08-004 §5.3 要求需在 P1/P2 阶段补齐，本轮仅建立目录与 `.gitkeep`，并在 `INDEX.csv` 中以 `PLANNED` 状态占位。

### 4.1 GD-P20（synthetic OTLP）的诚实口径

JPA-09-004 §9.2 要求统一事件模型覆盖八类事件，其中 TRACE_SPAN 一类在本机**无法真实采集**（无 OTLP 导出器，
且本轮不装新依赖）。两个选项里选了后者：

- ✖ 把该类记为「样本中不存在 → INCONCLUSIVE」——符合“不伪造”，但 §9.2 的模型覆盖度就永远无证据；
- ✔ 手写一个明标 `synthetic` 的样本，只做模型承载可行性与关联负样本，**不进 Golden 验收集**。

它与 GD-001/002/003 的关系是刻意的：时间轴对齐同一次 workload 运行窗口（JVM 启动
2026-11-28T22:28:54.610+0800，thread dump 22:29:04），线程名取自已脱敏的 GD-003，但 **resource 不携带
jvm.instance.id**，所以 POC-06 必须得出不把它绑到 JVM 实例的结论（§9.5 第 5 条）。

内置负样本（共 4 项，都是 §9.5 第 4/5 条需要的反例）：`a1b2c3d4e5f60005` 的 parentSpanId 指向不存在的 span；
`a1b2c3d4e5f60006` 无 `thread.name` 属性（subject 必为 None）；`b1b2b3b4b5b6b7b1` 的
`ghost-thread-not-present` 在本机任何来源都不存在；`b1b2b3b4b5b6b7b1.links[]` 显式指向
`a1b2c3d4e5f60003`（跳 trace 的显式链，用于区分 parent 与 link 两种语义）。

POC-06 实跑结果与断言语义见 `poc/reports/POC-06-实验报告.md` §7/§10。

### 4.2 GD-P21（synthetic GC Log）的诚实口径

GD-001/002/003 的结构事实由采集环境决定：行数、停顿数、未映射行数都不是我们定的。
后果是端到端只能写 `>=` 这类弱断言——**弱断言在退化时依然通过**（导入少了一半行也是绿的）。

GD-P21 补的就是这个洞：由 `scripts/gen-synthetic-events.py` 以固定种子（20261129）生成，
每一项计数都能从脚本参数推出来，所以 `crates/application/tests/import_e2e.rs` 能写 `==`。
两类样本分工不同、不可互替：真实样本证明「解析器读得懂世界」，合成样本证明「管线不吞数据」。

实测结构（6,081 行 / 716,924 B，sha256 前缀 `6aa434d1`）：

| 结构事实 | 数值 | 推导 |
|---|---|---|
| 总行数 | 6,081 | 7 头部 + 399×15（闭合 Young）+ 1×13（未闭合 Young）+ 2×6（Full）+ 60 独立安全点 + 3 无装饰器 + 1 超长 |
| `Pause` 文本行 | 803 | 2×399（Young 开始+收尾）+ 1（未闭合只有开始行）+ 2×2（Full） |
| `safepoint` 行 | 459 | 399 随周期 + 60 独立 |
| 带统一装饰器的行 | 6,078 | 总数 − 3 无装饰器 |

刻意掺入的四类边界（每项都对应一类真实故障，且都要求管线**报出来而不是咽下去**）：
无装饰器行 3（落 `LOG_LINE` 原文保留）、只有开始行的周期 1（`CYCLE_UNCLOSED`，且不得补造时长）、
阶段耗时无单位 2（`UNIT_UNKNOWN`，不得按 ms 猜）、320 字符超长消息 1（触发 `event_name` 截断，
用于验证截断不影响 byte range 定位）。日志轮转与锚点漂移两类**刻意不掺**：本样本要给的是
可精确对账的干净时间轴，那两类的负例在 `data-format` 的单测里覆盖。

它不是 Golden：`quality=RAW`，不进验收集，`INDEX.csv` 的 `expected_summary` 只描述结构事实。
更大规模的列式基准请把 `YOUNG_CYCLES` 改大后在临时目录里生成，**不要提交大文件**（JPA-08-004 §5.4）。

导入后的**解析侧实测**（下列每条数字都同时被 `tests/fixtures/scripts/verify.sh` 的
预期断言（全库 20 条，GD-P21 占 7 条）与 `crates/application/tests/import_e2e.rs` 的
`==` 断言钉住，两侧口径同源）：
一次导入产生 **408 行 `data_quality`**，码分布
`UNKNOWN_SEMANTIC_FIELD` 400 / `UNDECORATED_LINE` 3 / `UNIT_UNKNOWN` 2 /
`CYCLE_UNCLOSED` 1 / `DURATION_NOT_REPORTED` 1 / `MISSING_REQUIRED_FIELD` 1；
`rows_written` 17,296、`distinct` 定位行 10,890（多行折叠到同一物理键）、无时间戳 3 条。
三个必须点名的口径：

1. **400 条 `UNKNOWN_SEMANTIC_FIELD` 是已知噪声，不是数据损坏**。它们全部来自 400 行
   `gc,age` 的 JDK 21 真实语法位 `(max threshold 15)`——解析器按 JPA-07-004 §9.3
   「没见过的语法位不硬塞进已知语义」逐行报 WARNING。在开 `gc+age` 装饰器的日志上这是
   **每行一条**的规模，已登记为风险 R-26。测试钉住条数而不是放宽成 `>=`：将来给 `gc,age`
   补上语义映射时该断言会红，提醒同时重定基线，而不是让噪声悄悄变少也没人发现。
2. **`UNIT_UNKNOWN` 依赖解析器真的报出来**。`timeconv::parse_duration_with_unit` 必须以
   `ms`/`ns`/`us`/`s` 结尾才解得出（§14.3 不猜单位），裸数字 `2.5` 只会得到 `None`。
   为此 `UnifiedLine::duration_unit_missing` 区分了「原文没给耗时」（`DURATION_NOT_REPORTED`）
   与「给了数字没单位」（`UNIT_UNKNOWN`）——把两者混为一谈就违反 §15.4「明确标记缺失和不确定性」。
3. **INFO 级说明不进 `data_quality`**（§15.2：不影响可用性），改由 `SinkSummary::notes` 计数。
   没有这条分流，GD-001 的 20,695 条「record 由外部工具解码」会把问题表淹没到不可用。

### 4.3 GD-001（JFR）在 DoD-2 上的诚实口径

GD-001 的**事件内容**由外部工具 `jfr print --json` 解码（本机无 Rust JFR chunk 解码器，
provenance 记 `external-tool`，见 `meta.yaml` 与本目录 §6）。这带来一个不能假装解决的缺口：
外部工具只给事件序号，**不给事件在 chunk 内的字节区间**，因此实测
`located = 1`（仅 `JFR_CHUNK` 行）/ `unlocated = 20,710`（全部 `JFR_EVENT`/`JFR_STACK_TRACE`）。

端到端测试对这一份样本因此**不断言「每条记录都能回溯到字节」**，而是断言以下四条事实，
任何一条被伪造都会红：

- `JFR_CHUNK` 行必须带 `raw_record_id`（文件级字节锚点确实存在）；
- 每条 `JFR_EVENT` 的 `raw_record_id` **必须为空**——往里填任何值都是编造回溯链；
- `located + unlocated == records` 且 `unlocated > 0`（缺口被显式计量而非隐藏）；
- 每条 `JFR_EVENT` 的 `attributes_json` 必含 `external-tool`（来源可追责到工具与 JDK 版本）。

更根本的一层：`ParsedRecord`（`crates/data-format/src/ir.rs`）**没有父引用字段**，
`parent_refs_json` 全仓无写入方，而 `crates/query/src/request.rs` 已把 `K::Reference`
映射为 `parent_refs_json IS NOT NULL`——即「事件 → chunk」的父子链在 P2 的 IR 层没有承载位，
该谓词恒为空。已登记为风险 R-27（P3 补 IR 字段或删除该谓词映射，二者必须显式选定）。

### 4.4 GD-S01~S10（P3 场景样本）的口径

为什么不能只用 GD-001~003 验收：它们是**混合现象**的一份真实负载，能证明
「解析器不崩、数字对得上」，证明不了「分析引擎能发现问题并解释问题」。GD-S 段把
每个场景只放大**一类**现象，并把「我们故意制造了什么」写成可对账的表：

```
tests/fixtures/workload/MvpWorkload.java            # 十 mode 负载（--release 8 可编译）
tests/fixtures/workload/MvpWorkload.expected.yaml   # 已知答案主表（唯一真值源）
tests/fixtures/scripts/collect-scenarios.sh         # 采集 + 拆分 expected + 自校验 + 登记
```

| 编号 | mode | 秒 | 放大的现象 | 采集时必须成立的结构断言 |
|---|---|---|---|---|
| GD-S01 | `baseline` | 30 | 控制组（无异常） | 死锁段 == 0、BLOCKED == 0 |
| GD-S02 | `cpu` | 30 | 纯计算热点、零分配 | 栈里出现 `MvpWorkload.hot(Root\|Mid\|Leaf)`（实测 `hotLeaf` 被 JIT 内联，dump 只剩 `hotRoot`）、SUMMARY `bytes=0` |
| GD-S03 | `young-gc` | 60 | 高频短命分配 | JFR `jdk.GarbageCollection` ≥ 20 且 GC Log `Pause Young` ≥ 20（跨源一致） |
| GD-S04 | `full-gc` | 60 | 强引用堆积 + 显式 `System.gc()` | GC Log `Pause Full` ≥ 2 |
| GD-S05 | `alloc-big` | 60 | 2 MiB 大块即分即弃 | 分配事件 ≥ 20、`alloc_bytes_per_s` ≥ 下界 |
| GD-S06 | `lock-contention` | 45 | monitor 竞争 + ReentrantLock 竞争 | BLOCKED ≥ 1、`waiting for monitor entry` ≥ 1、-l 采集的 ownable 非 None ≥ 1 |
| GD-S07 | `deadlock` | 45 | 两个死锁环 + 两个不成环反例 | 死锁段 ≥ 2、SUMMARY `deadlock_pairs=2`、ownable 非 None ≥ 2、反例线程 ≥ 3 |
| GD-S08 | `pool-exhaust` | 60 | 池上限 + 慢任务堆积 | `pool_active_peak ≥ 3`、`pool_queue_peak ≥ 10`（池 36 s 排空，SUMMARY 瞬时值必为 0）|
| GD-S09 | `classload` | 60 | 运行时加载 600 个类（**300 从磁盘 + 300 纯 defineClass**） | `jdk.ClassLoad` ≥ 100 且**含 `jpa.diskgen`** 、`jdk.ClassDefine` ≥ 300 且归 `GeneratedLoader`、SUMMARY `classes ≥ 600` |
| GD-S10 | `longrun` | 600 | 10 分钟稳态（趋势/误报对照） | TICK ≥ 500、JFR GC ≥ 10 |

目录与登记约定：

- 一个场景同时产出**三份可关联样本**，分别落在 `jfr/`、`gclog/`、`threaddump/` 下的
  同名目录 `GD-S<nn>-jdk21-<os>-<arch>-<mode>`；三份共享 `meta.yaml` 里的
  `correlation.run_id` / `started_at_utc` / `sibling_dirs`，跨源对齐靠它。
- `INDEX.csv` 对应该场景有**三行**（同 `id`、不同 `type`），即唯一键是 `id + type`。
- Thread Dump 目录里有**三份快照**：`thread-dump.txt`（`jcmd Thread.print -l`，t=40%）、
  `thread-dump-2.txt`（同命令 t=70%，支撑「单次快照只能出候选」）、`thread-dump-l.txt`（`jstack -l`）。
  ownable 段的有无由 **-l 标志** 决定，与 jcmd / jstack 无关：同进程实测
  `jcmd Thread.print` 与 `jstack` 各 **0 处**，带 `-l` 各 **13 处**；本夹具两份 -l
  采集的 ownable 头数逐场景一致（GD-S06 各 24 处、GD-S07 各 21 处）。早期记录的
  「jcmd 那份给 0 处」是首轮 `^Locked` 顶格锚定造成的计数口径错。**R-31 的真风险不
  变**：采集缺 `-l` 时该段为空，必须读成「通道未报」而不得读成「没有锁持有」。
- 每个样本目录自带 `expected.yaml`，由脚本从主表按场景**原样拆出**（仅整体左移 4 空格），
  字段含 `intent / structure / lower_bound / analysis_must / analysis_must_not / evidence_channel`。
  拆副本不得手改，要改口径就改主表重采。
- 采集脚本自带**采集即校验**：结构断言不成立时记 `FAIL` 并让脚本退码非 0，
  不会把“采到了但现象没发生”的样本当成功入库。
- `--quick`（时长压到 ≤ 12 s）得到的样本 `quality: CANDIDATE`，**只证明通路**，
  不作为验收基线，也不得被任何测试当 GOLDEN 引用。
- JFR settings 不是一刀切 `profile`（2026-12-01 实跑校准，推翻原先的写法）：
  - **JDK 21 没有内置 `continuous`**（只有 `default` / `profile` / `minimum`），传
    `settings=continuous` 会得到 `[jfr,startup] Could not find file 'continuous'` 并且
    **VM 初始化失败** ⇒ 清单 D-25 原先「长窗口改用 continuous」的处置作废。
  - `default` 并不比 `profile` 瘦：体积由 **GC phase 事件**主导（GD-S03 本负载
    60 s 在 profile 下 8 573 455 B、GD-S04 12 661 327 B，均超本节开头的 5 MiB 上限；
    换成 default 仍 2.9 MB/20 s）。真正的开关是逐事件关闭
    `jdk.GCPhaseParallel` / `GCPhasePause*` / `TenuringDistribution` / `Metaspace*` /
    `GCReferenceStatistics` / `PromoteObjectInNewPLAB`（实测降到 444 663 B/20 s，而
    `jdk.GarbageCollection` 仍 317 条）⇒ GD-S03/S04/S10 采用该裁剪，代价是这几份
    样本**不覆盖 GC phase 级事件**（由 GD-S01/02/05/06/07/08 的 profile 样本覆盖）。
  - `jdk.ClassLoad` 与 `jdk.ClassDefine` 在 default/profile 里都默认关 ⇒ GD-S09 额外带
    `jdk.ClassLoad#enabled=true,jdk.ClassDefine#enabled=true`。**两者不等价**（首轮实测推翻
    了“defineClass 也算 ClassLoad”的假设）：`ClassLoader.defineClass(bytes)` **只**发
    `jdk.ClassDefine`，从磁盘经 `URLClassLoader` 读 class 文件才**同时**发两个（实测
    120/120）⇒ 负载改成双路径，否则 `jdk.ClassLoad` 事件里一条负载类都没有，
    八类归一化的「类加载」就没有 ClassLoad 正例可对账。
  - GD-S10（600 s）再把 `maxsize` 收到 `4m`（ring 满则丢最旧 chunk，宁可缩短窗口也不
    超入库上限），GC 日志只取 `gc,safepoint`（`gc*` 明细在 600 s 下会到 4.2 MB）。
  - 需要火焰图类断言时用短场景（GD-S02），长窗口只用来验趋势。

### 4.5 待补场景清单

以下三类不能靠 `MvpWorkload` 在当前环境造出来，因此**不虚报**入库：
`oom`（需真 OOM 与 hprof）、`levict`（需容器内存限制）、`virtual-threads` 专用的
carrier 形态（GD-003 仅顺手带入）。它们仍按 `INDEX.csv` 里的 `PLANNED` 占位，
进哪个阶段由 P4 计划决定。

原列表里的「JDK 8 矩阵采集」**已在 P3 落地**（本机存在 `jdk1.8.0_202`）⇒ 见 §4.6。
`GD-P18` 那行 `PLANNED` 占位保留不动：它登记的是 P2 期的编号段、指向一个从未
产生过的目录，若把 `status` 改成非 `PLANNED`，`verify.sh` 会去解析那个不存在的
路径并把好端端的矩阵判成损坏样本。JDK 8 Legacy 的真实证据在 `GD-V1`/`GD-V2`。

### 4.6 GD-V1~V6（GC Log 版本 × 收集器适配矩阵）的口径

WP-P3-006 要证的是「同一个语义在不同 JDK/不同收集器下写成不同字样」这件事
解析器都接得住，而 GD-S 段十份样本全是 **JDK 21 + G1 + unified**——版本矩阵只有
一个格子被真实数据证明过。`tests/fixtures/scripts/collect-gc-variants.sh` 用同一个
`MvpWorkload --mode young-gc`（`--duration 15 --workers 4 --seed 20261201`）把本机
能真实产生的格子补齐：

| 臂 | JDK | 收集器 | 格式 | 大小 / 行数 | 实测关键计数 |
| --- | --- | --- | --- | --- | --- |
| GD-V1 | 8.0_202（x86_64） | Parallel | Legacy `-Xloggc` | 51,708 B / 353 | `legacy_pause_count=338`、`unparsed_line_count=13` |
| GD-V2 | 8.0_202（x86_64） | G1 | Legacy `-Xloggc` | 223,005 B / 4,061 | `legacy_pause_count=750`、`unparsed_line_count=3,309` |
| GD-V3 | 21.0.13.1（arm64） | Parallel | Unified `-Xlog:gc*,safepoint` | 504,215 B / 3,526 | `collector_pause_count=500`、`unparsed=0` |
| GD-V4 | 21.0.13.1（arm64） | ZGC（非分代） | 同上 | 817,612 B / 6,116 | `collector_pause_count=453`、`unparsed=0` |
| GD-V5 | 21.0.13.1（arm64） | Shenandoah | 同上 | 1,413,347 B / 12,459 | `collector_pause_count=384`、`unparsed=0` |
| GD-V6 | 21.0.13.1（arm64） | Serial | 同上 | 305,119 B / 2,152 | `collector_pause_count=304`、`unparsed=0` |

六份合计 3,315,006 B，单文件上限 1,413,347 B（均 < 5 MiB 入库上限）。每臂只产
`raw/gc.log` + `raw/stdout.txt` + `meta.yaml`，**不产 JFR/Thread Dump**：矩阵要证的是
语法适配，跨源关联是 GD-S 段三件套的职责，重复采集只会把体积花在无关产物上。

GD-V 段**不建 `expected.yaml`**（该文件只给有 `analysis_must` 的场景），但它同样必须
能被 `verify.sh` 的 A 类校验跑到：`meta.yaml` 里得写 `file: raw/gc.log` 与 `expected:`
列表，且与 INDEX.csv 的 `expected_summary` **逐字同源**（首轮只写了 INDEX，导致
`verify.sh` 全量模式报 6 项「样本文件缺失」而 `--index` 模式全绿——两个模式都绿
才算校得上，见清单 §5 偏差 D-33）。

三条必须知道的度量口径（本轮实测纠出来的，旧 key 直接复用会写出恒假或恒真条件）：

- `gc_pause_count` 的字样集是 `Pause Young|Pause Full|Pause Remark|Pause Cleanup`，因此
  对 **ZGC 恒为 0**（pause 时长写在 `[gc,phases]` 的 `GC(N) Pause Mark Start 0.005ms` 上，
  一轮 3 个 pause）、对 **Shenandoah 也漏**（`Pause Init Mark (unload classes)`）、对
  **Legacy JDK 8 恒为 0**（根本不写 `Pause Young`）；对 G1 还会**双计**（`gc,start` 与
  收尾行各命中一次，GD-S03 实测 1,910 = 955×2）。拿它给 ZGC 臂写下界得到的是一条
  恒假断言，给 Legacy 臂写则等于没有断言。
- 因此新增 `collector_pause_count`（`GC\([0-9]+\) Pause .*[0-9]\.[0-9]+ms$`，四种 unified
  收集器实测均为 1 行/pause）与 `legacy_pause_count`（`\[(Full )?GC `），Unified 臂用前者、
  Legacy 臂用后者。三个 key 在 `collect-gc-variants.sh` 与 `verify.sh` 里是**逐字同式**的
  定义——两边写法不一致时，登记条件不是「松」而是「没人校得上」，比没有条件更危险。
- `unparsed_line_count` 是「不符合任何已知装饰/时间戳/GC 行前缀」的原文行数，用作
  `UNPARSED_LINE` 质量记录的**外部交叉基准**（GD-V2 的 3,309 行是 JDK 8 G1 的 region /
  survivor 明细与 VM 版本头，它们既不是解析失败也不该被丢弃）。

诚实限制（不得被下游当成已验证）：

- **JDK 8 两臂经 Rosetta 运行**（本机只有 x86_64 发行版）⇒ 日志**格式**证据成立，
  时序/开销类结论不代表真实 x86 硬件行为（JPA-09-001 §6），`meta.yaml` 里
  `rosetta: true` 与 `caveats` 已写明。
- **本机无 JDK 9/10/11/17** ⇒ Unified 早期（JDK 9-10 无 `gc` 装饰器分层）与 JDK 11/17
  中间态仍只有代码路径、没有真实数据（JPA-09-001 §11 记环境受限）。补采需要多 JDK
  安装（R-13），**不用手写样本冒充**——§2.6 禁止 synthetic 充当解析器正确性验收依据。
- 采集脚本每臂有**双门槛**：期望关键字必须命中（证明收集器真生效，V5 首轮就因把
  `Pause Init Remark` 当成期望字样而被拦下）+ 可测回收次数 ≥ 3；不满足直接退码非 0，
  不会入库一份「有格子没数据」的矩阵。

## 5. 大文件与 Git LFS

- 单样本 ≤ 5 MB：直接由 Git 跟踪（首批三份均在此范围）。
- \> 5 MB 的 HPROF / 长时 JFR：**不得直接提交**。按以下顺序处理：
  1. 优先在 `meta.yaml` 中以 `external: true` + `sha256` + `location` 登记，文件存放到项目约定的外部对象存储；
  2. 仓库启用 `git lfs install` 后再追加 `.gitattributes` 中的 `filter=lfs` 规则（当前**未启用 LFS**，`.gitattributes` 仅声明 `binary` 属性，避免无 LFS 环境克隆失败）。
- `.gitignore` 已排除 `tests/fixtures/**/raw/*.hprof` 与 `*-large.jfr`，防止误提交。

## 6. 校验

```bash
# 采集首批 JDK 21 混合基线样本（GD-001~003；需本机存在 JDK 21；默认 30s / 6 worker）
tests/fixtures/scripts/collect-jdk21.sh [durationSeconds] [workers]

# 采集 P3 场景样本（GD-S01~S10，约 18 分钟；可 --only/--exclude/--quick）
tests/fixtures/scripts/collect-scenarios.sh --exclude S10

# 采集 GC Log 版本 × 收集器矩阵（GD-V1~V6，约 2 分钟；可 --only V4,V5/--duration）
tests/fixtures/scripts/collect-gc-variants.sh

# 校验已入库样本的完整性与预期结果
tests/fixtures/scripts/verify.sh            # 全部
tests/fixtures/scripts/verify.sh GD-001     # 单个
```

两条已验证的环境约束（写脚本文档时轻易踩到）：

- `jcmd Thread.print` 必须在与被采 JVM **相同的 `TMPDIR`** 下调用（本例 `/tmp`），否则报 “Unable to open socket file …/.java_pid<pid>”；且后台任务的 `$!` 必须是 JVM 本身（需 `exec` 替换子 shell）。
- 两个脚本均 `export LC_ALL=C`：macOS 自带的 bash 3.2 在 UTF-8 locale 下会把紧跟变量名的全角字符（如‘）’）字节误归入标识符，触发假“unbound variable”。

`verify.sh` 退出码非 0 表示样本损坏或预期断言失败，此时依赖该样本的 PoC/测试结论均视为不成立。
