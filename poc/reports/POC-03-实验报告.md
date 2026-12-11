# POC-03 实验报告：JFR 文件解析验证（自研 record 解码 + 四层交叉验证）

> 依据 `JPA-09-004《技术验证与 PoC 计划》.md` §6 执行，报告结构遵循 §22.1，结论分类遵循 §22.2，证据要求对应 §22.3。
> 本报告所有数字均为本机真实运行结果。主轮复跑命令（产物写回 `poc/reports/data/`，路径不含用户主目录）：
>
> ```bash
> cargo run --release --offline --manifest-path poc/Cargo.toml -p poc-03-jfr -- run \
>   tests/fixtures/jfr/GD-001-jdk21-darwin-arm64-baseline/raw/recording.jfr \
>   --golden-dir poc/poc-03-jfr/golden --corpora poc/poc-03-jfr/corpora \
>   --jfr-bin /Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home/bin/jfr \
>   --export poc/reports/data/POC-03-gd001-export.json
> ```
>
> 本轮的实质进展不是「解码器写完了」，而是**推翻了三个自以为是的前提**：
> 文件内的 `FLR\0` 不等于下一个 chunk（§10.1）、`metadataId` 相邻相等不等于类型表未变（§10.3）、
> 「损坏样本都留下了可见问题」这句话本身是假的（§10.4）。每一条都有可证伪的实测支撑。

## 1. 基本信息

| 项目 | 内容 |
|---|---|
| PoC ID | POC-03 |
| 实验名称 | JFR 文件解析验证（Rust 自研 record 级解码器的格式兼容性、正确性与开销） |
| 规范依据 | JPA-09-004 §6（§6.1 目标 / §6.2 十项实装 / §6.3 测试数据 / §6.4 对照七项 / §6.5 六项通过条件 / §6.6 失败处理）；格式口径 JPA-03-003 JFR 采集规范、JPA-07-004 解析器技术规范；判定用语 JPA-09-001 §16.5 |
| 执行版本 | git HEAD `c6b7478` + 未提交工作区改动（`poc/poc-03-jfr` 为本轮新建，尚未 commit，见 §12 第 7 条） |
| 执行时间 | 2026-11-28 ~ 2026-11-30（UTC 至 2026-11-30T14:29Z 收口） |
| 工程位置 | `poc/poc-03-jfr/`：**15 个源文件**（`lib / reader / header / metadata / pools / value / strings / fields / event / timestamp / decode / crosscheck / golden / report / main`）+ `java/JfrExport.java`（层 (3) 对照程序）+ `golden/*.expected.yaml`（层 (4)，2 份）+ `corpora/`（18 份损坏样本，由 `make-corpora` 生成） |
| 测试规模 | `cargo test -p poc-03-jfr`：**153 lib + 2 integration 全绿**（本轮新增 5 例，见 §10.5）；`cargo fmt --check` 与 `cargo clippy --all-targets -- -D warnings` **均 clean** |
| 负责人 | 数据基础设施方向（P3 入口门禁） |
| 结论 | **CONDITIONAL**（§15；§6.5 六条中五条 PASS、一条 NOT_RUN 移交 POC-08；限制见 §12） |

## 2. 技术假设

对应 §6.1「验证格式兼容性、解析正确性和性能」，逐条给验证方式与实测结果：

| 编号 | 技术假设 | 验证方式 | 结果 |
|---|---|---|---|
| A1 | JFR 的 chunk 边界可由自研扫描器重建 | GD-001 全文扫 `FLR\0` + 按 `chunkSize` 跳转，与 JDK `ChunkHeader.nextHeader()` 语义比对 | **成立，但扫描法本身是错的**：GD-001 内 31 处 `FLR\0`，其中 29 处是 chunk **内部**的头快照。正确做法是只按 `absoluteChunkEnd = start + chunkSize` 前进（§10.1） |
| A2 | 常量池可在单遍扫描中重建并支持跨 chunk 复用 | 池块/项/flush 计数 + 未解析引用计数；`two.jfr` 上验跨 chunk 复用 | **成立**：GD-001 池 36 typeId / 3 855 项 / 135 块 / flush 88，**未解析引用 0**；跨录制样本上跨 chunk 复用 933 项亦为 0 残留 |
| A3 | 事件是「size 前缀记录平铺」，不需要外部索引即可完整遍历 | size 自洽率（`consumed == declared`）逐条核对 | **成立**：18 530/18 530 自洽率 **1.0000**，overrun/zeroSize/headerError 全 0 |
| A4 | sequence encoding（同类型差分 + delta 数组）可被自研解码还原 | GD-001 的 `execution-samples` 序列事件 + `--limit` 分窗 | **成立**：栈帧 72 810 帧 **未解帧 0**、截断栈 0；带栈事件 10 345 |
| A5 | 时间戳换算（tick → epoch）在真实样本上语义正确 | 与层 (2)(3) 的 `startTime` 逐条比 + 首末事件落到可读 UTC | **成立**：18 530 条无一条早于 chunk 起始，首 ⇒ `2026-11-28T14:28:54.887639166Z`，末 ⇒ `14:29:24.896779000Z`（30.009 s，与录制声明 30 s 吻合），divisor=1 |
| A6 | 同一类型名在不同 chunk 的 type id 一致（可拿名字唯一索引 id） | 多 chunk 样本对账 | **不成立（本轮推翻）**：`two.jfr` 里 `jdk.ActiveSetting` 同时是 1478 与 1506。类型表是 **chunk 级**，`by_type` 必须按 `(chunk, type id)` 键（§10.2） |
| A7 | `metadataId` 相邻相等 ⇒ 类型表未变（可跳过重解析） | 表内容摘要对比 | **不成立（本轮推翻）**：`two.jfr` 的 `metadataIds=[1,1]` 但两张表内容不同。复用判定改为 **表内容 FNV 摘要**（§10.3） |
| A8 | 损坏文件的处理「不崩溃」等价于「检出了问题」 | 18 份 corpora 逐份分类：panic / 显式拒绝 / 实质问题 / 仅信息项 | **不成立（本轮推翻）**：13 份「解析成功」里有 2 份实质问题为 0。gate 3 的证据行原来把这两份也算成「留下了可见问题」（§10.4） |
| A9 | 外部对照（`jfr summary`、`jdk.jfr.consumer`）可作正确性证据 | 四层交叉验证 + 非法拼接负对照 | **部分成立**：合法文件上一致（GD-001/fresh/C-17）；**非法输入上参考实现自己错报**（§10.5），故只有层 (4) golden 是独立证据 |

## 3. 实验目标

1. **实装层**：把 §6.2 十项做到字节级可用，且每项都有单测或 golden 断言兜底。
2. **对账层**：按 §6.4 七项（chunk 数 / 事件数 / 事件类型 / 时间戳 / 线程 / 栈 / 关键字段）与外部实现逐项交叉，明确「同源」与「独立」的证据分级。
3. **可证伪层**：§6.5 六条门槛逐条判红，且必须给出「在什么输入下会翻车」——本轮的 A6/A7/A8 三条就是被负对照样本推翻的。

**不作为本 PoC 目标**：大文件与流式上限（§6.5 第 4 条移交 POC-08）、HPROF/JFR 之外的格式、`jdk.jfr.consumer` 全字段导出、生产环境在线录制。

## 4. 实验环境

| 项目 | 实测值 | 采集方式 |
|---|---|---|
| 主机 | Apple M1 / 8 核 / 16 GB / macOS 26.6.2（Darwin 26.6.2）arm64 | `uname -a` |
| Rust | rustc 1.99.1，`poc/rust-toolchain.toml` 固定；`--release --offline` | `rustc --version` |
| JDK 21（主对照） | **Temurin OpenJDK 21.0.13.1**（arm64），`jfr` 工具在 `<home>/bin/jfr`（70 448 B） | `/usr/libexec/java_home -V` |
| JDK 8（兼容性） | **Oracle JDK 1.8.0_202**（x86_64），JFR 需商用解锁参数 | `java -version` 实测（**不信任 `java_home -v` 的回落**） |
| JDK 11 / 17 / 25 | **本机不可得** → §6.3 要求的这三档记 **UNSUPPORTED（环境受限）**，非失败 | `/usr/libexec/java_home -V` 仅列出 21 与 8 |
| 离线约束 | 全程无网，仅用 `std` + 既有 workspace 依赖，`poc-03-jfr` 零外部 crate | `Cargo.toml` |
| 层 (3) 运行环境 | `javac`/`java` + Temurin 21；`JfrExport.java` 导出 JSON | 见 §6 方法 |

## 5. 实验数据

§6.3 要求的八类样本，实际到位情况（指纹全量存 `poc/reports/data/`，尺寸/sha 前缀见下表）：

| 样本 | 大小 B | sha256 前 8 | 版本 | 覆盖的 §6.3 类目 |
|---|---|---|---|---|
| **GD-001** `tests/fixtures/jfr/GD-001-jdk21-darwin-arm64-baseline/raw/recording.jfr` | 651 633 | `7c952df9` | 2.1 | Java 21、30 s baseline 全事件、单 chunk、声明 18 666 记录 |
| **fresh.jfr** | 325 173 | `b2aaac37` | 2.1 | 不同事件配置 + **从未参与调参的干净样本**（6 s / `settings=default`，用于防「对着 GD-001 过拟合」） |
| **multi.jfr** | 334 027 | `651ecd3d` | 2.1 | 试图用 `maxchunksize=64k` 造多 chunk ⇒ **实际仍 1 chunk**（§12 第 3 条） |
| **two.jfr**（`multi.jfr` + `fresh.jfr` 拼接） | 659 200 | `16ee0f2a` | 2.1 | **多 chunk 负对照**（跨录制非法拼接，§10.5 的核心证据） |
| **C-17-two-chunks.jfr**（GD-001 自拼接） | 1 303 266 | — | 2.1 | **多 chunk 正对照**（同一录制的时钟与类型表都连续） |
| **C-01~C-18**（`poc/poc-03-jfr/corpora/`，`make-corpora` 生成） | 0 ~ 1 303 266 | — | 混合 | 损坏文件 / 不完整文件 / 边界（空、1 B、30 B、仅头、坏魔数、版本 99.99、`chunkSize` 0/巨大、cp/md 越界、截断 50%/尾/池尾、mid 翻字节、zero-size 记录、尾垃圾、第二 chunk 损坏） |
| **jdk8.jfr** | 163 598 | `5a979fc5` | **0.9** | Java 8 的 JFR 格式（结论见 §8.4） |
| Java 11 / 17 / 25 | — | — | — | **UNSUPPORTED**：本机无该等 JDK，不得用「推测的格式差异」填空 |

## 6. 实验方法

**四层交叉验证，证据分级明写**：

| 层 | 手段 | 独立性 | 结论权重 |
|---|---|---|---|
| (1) | 自研 `poc-03-jfr` 解码 | 无 | 被测对象 |
| (2) | `jfr summary`（Temurin 21）chunk/事件/类型计数 | **与 (1) 同源**（同一份格式理解的另一实现） | 一致性证据，不证正确 |
| (3) | 自写 `java/JfrExport.java` 用 `jdk.jfr.consumer.RecordingFile` 导出同批字段值 JSON | **与 (1) 同源** | 字段值一致性证据 |
| (4) | `golden/*.expected.yaml` **手工字节级期望** | **独立** | 唯一能证伪「格式理解错误」的证据 |

执行动作：`run` 子命令编排 (1)~(4) 并按 §6.5 出门禁表；`golden` 单跑层 (4)；`corpora` 单跑 18 份损坏样本；`dump-metadata` / `dump-threads` / `dump-pools` 出中间产物；`make-corpora` 从 GD-001 生成损坏语料；`selftest` 跑内部断言。层 (3) 的 JSON 由 `JfrExport` 真实跑 Temurin 21 产生，**不手写、不推断**。

样本构造纪律：`fresh.jfr` 在解码器完成**之后**采集，且未参与任何门槛调参——它是本轮唯一「解码器没见过」的干净样本，用于检验 §12 第 1 条的过拟合风险。

## 7. 实验参数

| 参数 | 值 | 依据 |
|---|---|---|
| `event_limit`（主轮） | `None`（全量） | §6.5 第 4 条要求「可分窗」，分窗在 §11 单独验 |
| `event_limit`（corpora） | 200 000 | 损坏样本兜底，防无限循环 |
| `keep_events` | 主轮 `true`；corpora `false` | 大样本内存可控 |
| 层 (3) 配对窗口 | 按 `(kind, startNanos)` 配对，全量导出 18 530 → 参与对账 1 836 | 导出侧只带被选字段的事件；差值显式上报不隐藏 |
| 时间容差 | 标量按类型精度（`float` 按 f32 比），时间戳**零容差** | 宽容差会把真差异糊掉 |
| 线程名归一 | `null ≡ ""`，但**计入 `null_vs_empty` 计数** | 语义相同、形态不同，静默抹平会掩盖 metadata 差异 |
| 门槛判红 | 任一条 FAIL ⇒ 整体 FAIL；仅 NOT_RUN ⇒ CONDITIONAL | §22.2 |

## 8. 实验结果

### 8.1 主轮（GD-001，四层全开）

```
chunks = 1
  #0 start=0 size=651633 v2.1 md=8261 cp=651538 finished=true finalChunk=false
     types=279/事件类型=183 池块=135 事件=18530 status=ok
记录 = 事件 18530 + checkpoint 135 + metadata 1（未知 type id 0 种 / 非事件 0 条 / 解析失败 0 条）
自洽 = overrun 0 zeroSize 0 headerErrors 0 sizeMismatch 0 比率 1.0000；越前 0 B
抽取 = 带线程 13804/18530 带栈 10345 帧数 72810 未解帧 0 截断栈 0 未解析引用 0 时间异常 0
池   = typeId 36 个 / 项 3855 块 135 flush 88 跨chunk复用 0 待解残留 0
串   = utf8 0 charArray 2044 latin1 0 常量池 0 空 0 null 0
问题 0 条 / 信息 2 条
```

§6.4 七项对照逐条：chunk 数 1=1、事件数 18 530=18 530、事件类型 185 行逐行相等、时间戳 18 530 条零差异、线程 745 对全字段相等、栈 72 810 帧零未解、关键字段 1 836 条配对 0 差异。

### 8.2 门禁判定（§6.5 六条 + 追加两条独立证据门槛）

| # | 条件 | 判定 | 证据 |
|---|---|---|---|
| 1 | 正常文件解析结果与对照结果一致 | **PASS** | 层 (2) 185 行逐行相等；层 (3) 总数 18 530 相等 |
| 2 | 不支持的事件能够明确标记 | **PASS** | 未知 type id 0 种 / 非事件 0 条 / 字段解析失败以 `UnresolvedRef` 留证 0 条，均计数不丢弃 |
| 3 | 损坏文件不会导致进程崩溃 | **PASS** | 18 份 0 panic；显式拒绝 5；实质检出 11；**仅信息项 2（不写成本门槛的检出证据，§10.4）** |
| 4 | 大文件能够流式解析 | **NOT_RUN** | 本轮最大 1 272 KiB < 50 MiB；移交 POC-08 |
| 5 | 解析结果保留原始来源信息 | **PASS** | 18 530/18 530 事件带 `(chunk, position, declaredSize, consumed)` |
| 6 | 事件时间语义正确 | **PASS** | 无一条早于 chunk 起始；divisor=1；质量异常 0 |
| 7 | （追加）层 (4) golden 全命中 | **PASS** | 29/29 |
| 8 | （追加）层 (3) 字段值逐条相等 | **PASS** | 1 836/1 836 配对无差异 |
| 9/10 | （追加）chunk 数 / 事件总数与层 (2)(3) 一致 | **PASS** | 1 chunk、18 530 双方一致 |

**整体：CONDITIONAL（9 PASS / 1 NOT_RUN）**。

### 8.3 干净样本与多 chunk 正对照

| 样本 | 判定 | 关键点 |
|---|---|---|
| fresh.jfr（325 173 B，未参与调参） | **8 PASS / 2 NOT_RUN → CONDITIONAL** | 层 (2) 185 行零差异；层 (3) **3 183/3 183 全量导出配对无差异（未采样）** |
| C-17-two-chunks.jfr（1 303 266 B，同录制自拼接） | **8 PASS / 2 NOT_RUN → CONDITIONAL** | 层 (3) **24 930/24 930** 字段级全等；chunk 数 2 一致；`metadataIds=[1,1]` 且**表摘要相同 ⇒ 判复用**；时间窗口零越前 |

### 8.4 JDK 8 实测（不推断）

`jdk8.jfr`（163 598 B，头 `46 4c 52 00 0000 0009` ⇒ **v0.9**）：自研解码器**显式拒绝并 exit=3**，Temurin 21 的 `jfr summary` 同样拒绝且措辞一致（`File version 0.9. Only ... 1.x and 2.x ...`）。JDK 8u202 侧需 `-XX:+UnlockCommercialFeatures -XX:+FlightRecorder` 才能产出该文件，且**无 `jfr` 命令行工具**。⇒ §6.3 的「Java 8 可用的对应 JFR 格式」= **UNSUPPORTED（版本格式代差，非实现缺陷）**，该结论进 ADR-005 的能力矩阵。

## 9. 性能数据

口径纪律（吸取 POC-07 §12 教训）：下列 wall 均**含进程启动与门禁自身开销**，**不得**当作解析吞吐引用；子进程 `ru_maxrss` 在 macOS 上是累计高水位，**无法按次归因**，故本轮不给内存峰值结论。

| 测量 | 中位 wall（n=7） | 折算 | 口径说明 |
|---|---|---|---|
| `run GD-001`（含层 (4) 29 例重复读夹具） | 476.2 ms | 1.4 MB/s | 含门禁编排，非解码吞吐 |
| `run C-17`（2 chunk） | 683.2 ms | 1.9 MB/s | 同上 |
| `corpora`（18 份，8.4 MB，`keep_events=false`） | 1 151.9 ms | **≈8.4 MB/s** | 最接近纯解码路径的一档 |
| 事件速率（GD-001 全量 keep_events=true） | — | 38 911 事件/s | 含进程启动 |
| 内存峰值 / 50 MiB 以上吞吐 / 流式上限 | **本轮不判定** | — | 移交 POC-08（§11 规模等级 + 驻留集差值口径） |

## 10. 正确性验证

### 10.1 推翻假设 A1：chunk 内的 `FLR\0` 是头快照，不是下一个 chunk

GD-001 全文扫到 **31 处** `FLR\0`。独立用 python 复算事件链后确认：其中 **29 处**是 30 条 `(typeId=1, size=95)` 的 in-stream checkpoint 记录（27 B 记录前缀 + **68 B chunk 头快照**）内嵌的上一代头。快照的三个特征全部实测成立：`chunkSize` 字段写的是**自身结束位置**（30/30 满足 `field == pos + 68`）、`cp == size - 95`、byte 64 是递增 generation（2..30），**末份与 `header@0` 逐字节相同**。

JDK 源码侧权威确认：`jdk.jfr.internal.consumer.ChunkHeader.nextHeader()` 只按 `absoluteChunkEnd = start + chunkSize` 跳转，**从不扫描 chunk 内部魔数**。因此：魔数扫描只用于诊断（`IssueKind::ScanHeaderSnapshot`，信息类），chunk 前进一律按声明长度；文件末尾判定用 `fileState == 0` + `fileSize == absoluteChunkEnd`（`HEADER_SIZE=68`、`FILE_STATE_POSITION=64`、`FLAG_BYTE_POSITION=67`、`MASK_FINAL_CHUNK=1<<1`；GD-001 单 chunk 终态文件 **不带** FINAL_CHUNK 位）。

### 10.2 推翻假设 A6：type id 是 chunk 内编号

`two.jfr` 上 `jfr summary` 对 `jdk.ActiveSetting` 出 **两行**（1478/10 050 与 1506/10 391），自研 `by_type` 也确有这两个 id。旧实现按「名 → 唯一 id」查表，于是拿 A chunk 的计数比 B chunk 的行，产出 **`360≠360` 这种计数相等却判红**的误导证据（判红条件含字节维度）。修复三处：`EventStats::by_type` 改为 **`(chunk, type id)` 键**、`Metadata::ids_of_name()` 支持一名多 id、`compare_counts` 两侧**先按类型名聚合**再比，且 `CountDiff::describe()` 只打印真正不一致的维度。聚合口径为**全文件**，逐 chunk 口径交给层 (4) 与 chunk 数门槛。

### 10.3 推翻假设 A7：`metadataId` 相等 ≠ 类型表未变

`two.jfr` 两个 chunk 都声称 `metadataId=1`，但两张类型表内容不同（`jdk.ActiveRecording` 与 `jdk.DirectBufferStatistics` 的 id 互换）。旧代码据此标 `metadata_reused`，并在报告里写「=> 类型表未变」——**这句结论是假的**。修复：新增 `Metadata::table_digest()`（FNV-1a 覆盖 id/名称/字段声明/顺序），复用一律按摘要判定；同 id 不同表时上报**实质问题** `IssueKind::MetadataIdCollision`。

### 10.4 推翻假设 A8：损坏样本的检出证据原来在说谎

18 份 corpora 的真实分布：**5 份显式拒绝、11 份留下实质问题、2 份静默接受**。原 gate 3 写成「其余留下可见问题（截断/跳过计数）13 份」——把 C-13-flip-mid（翻了一个未影响解析的字节）与 C-17（本就是合法拼接文件）也算成了检出。修复后 gate 3 证据行分列两个数，并把 `silent` 计入限制而**不是**计入检出能力背书。门槛本身仍只保证「不崩溃」，不替检出率背书。

### 10.5 负对照 `two.jfr`：非法拼接上自研比参考实现更正确

三个新 IssueKind 在 two.jfr 上全部命中（`问题 3 条`）：

1. `FinalChunkMidFile` —— chunk #0 `flagByte=0x03` 已置 MASK_FINAL_CHUNK，但声明尾 334 027 < 文件大小 659 200；
2. `ClockBaseRegression` —— chunk #1 相对 #0 `startNanos` 倒退 506 325 189 000 ns、`startTicks` 倒退 271 400 417；
3. `MetadataIdCollision` —— 见 §10.3。

**并且证明 gate 1 的残余差异是 JDK 错报而非我方错报**：把两个 chunk 拆回原始文件单独跑 `jfr summary`，`multi.jfr` 给 `ActiveRecording 1/67` + `DirectBufferStatistics 1/23`，`fresh.jfr` 给 `ActiveRecording 1/66` + `DirectBufferStatistics 1/23`，相加 = **2/133 与 2/46**，与自研对 two.jfr 的计数**逐字节相等**；而 `jfr summary` 直接读 two.jfr 报的是 `ActiveRecording 3(156)` 与 `DirectBufferStatistics 1(23)`——它把一行的类型归错了（正是 §10.3 的 id 撞车）。同时 `jdk.jfr.consumer.RecordingFile` 在同一文件上抛 **`Unknown string encoding -1`** 导致导出 JSON 截断（line 5190）。⇒ 该样本的 gate 1 **FAIL 保留不删**，但自动追加一条限制说明其机制，不冒充解码缺陷。

对照组 C-17（同录制自拼接）三项 Issue 全不命中、`问题 0 条`、gate 1/6 双 PASS ⇒ 证明这三项检查**不会把合法多 chunk 误判为损坏**。

### 10.6 层 (4) golden：29 条手算期望

`format-semantics.expected.yaml` 28 条 = varint 边界 11（含**九字节非规范形态** `-2^56`、`-1` 的非规范九字节、2^31 跨界）+ 头 2（GD-001 真实头逐字段 + `fileState=255` 写入中头）+ 字符串编码 6（未命名/空串/池 key 0 = null/UTF-8/char 数组按 varint 而非定宽 2/Latin-1 码位）+ 时间戳 6（divisor 1 与 3、tick 早于 chunk 起始、divisor=0 正 delta 饱和 `i64::MAX`、divisor=0 零 delta 不动、溢出 `i64::MIN`）+ 池 3（索引解引用、键 0 存在时取值、键 0 不存在时才是显式 null）；`gd-001.expected.yaml` 1 条 = GD-001 全量平铺（18 530 事件 / 18 666 记录 / 81 distinct 类型 / 自洽率 1000‰）。

**层 (4) 的装载缺陷已修**：`pick_golden_dir()` 原先从仓库根跑会取不到目录，导致层 (4) 静默 0 条 = **假绿灯**；现在目录缺失即 `NOT_RUN` 并可被 integration 测试 `golden_dir_is_present_and_parsed` 抓到。

### 10.7 本轮新增/修正的可证伪单测（5 例）

| 测试 | 断言 |
|---|---|
| `decode::concatenated_recordings_are_reported_as_structural_issues` | 造出的拼接字节流必须命中 `FinalChunkMidFile` + `ClockBaseRegression`，且**不得**影响事件读取（2 chunk / 2 事件），二者必须 `!is_informational()` |
| `decode::same_metadata_id_with_different_table_is_a_collision` | 同长度改类型名 ⇒ 摘要变、`metadata_reused=false`、`MetadataIdCollision` 计 1 |
| `decode::multi_chunk_file_walks_every_chunk`（追加断言） | 同表 ⇒ 摘要相等且 `reused=true`，三项新检查**不得误报** |
| `metadata::table_digest_is_stable_and_sensitive_to_declarations` | 同表稳定；改字段名敏感；只换 `type_order` 顺序也可区分 |
| `crosscheck::same_name_across_chunks_is_aggregated_not_row_matched` + `describe_prints_only_the_differing_dimension` + `report::corpora_gate_needs_real_files`（追加断言） | 多 chunk 按名聚合后无假红且少 1 条能抓到；证据行不得出现 `360≠360`；gate 3 必须分列 `实质问题检出` 与静默接受 |

## 11. 资源消耗

| 项 | 实测 | 说明 |
|---|---|---|
| 单文件解码 CPU | 651 KB 全量（keep_events=true）端到端 **476 ms**，其中解码占比未拆分 | 门禁含层 (4) 重复读夹具 |
| 内存 | **不判定**（`ru_maxrss` 累计高水位不可按次归因） | POC-08 用驻留集差值重测 |
| 事件上限保护 | `--limit N` 生效：达到即置 `limit_reached`，不再判 `EventsAborted` | §6.5 第 4 条的分窗可用性 |
| 大文件 | 未测（最大 1 272 KiB） | 移交 POC-08 S0~S4 |
| 外部对照开销 | `jfr summary` 每次子进程约数十 ms；`JfrExport` 全量导出 18 530 条 JSON 420 128 B | 层 (2)(3) 只在门禁轮跑 |

## 12. 已知限制

1. **样本面窄**：真实录制只有 5 份（GD-001 / fresh / multi / two / jdk8），其中「合法多 chunk」靠**同录制自拼接**（C-17）构造，JDK 未能产出真实的连续多 chunk 文件（§12 第 3 条）。JDK 11/17/25 完全未覆盖。
2. **大文件与流式未验**：§6.5 第 4 条 NOT_RUN，结论由 POC-08 承担；本轮不得引用「能流式处理 50 MiB」这类说法。
3. **`maxchunksize` 未造出多 chunk**：`multi.jfr`（`maxchunksize=64k`，334 027 B）真实仍是 **1 chunk**，与 JDK 行为一致（该参数只约束 flush 粒度，不强制切 chunk）。多 chunk 只能靠拼接构造，因此「同一录制自然产生的多 chunk」仍未被任何样本覆盖。
4. **层 (2)(3) 与自研同源**：即便全绿也只证明「同一格式理解下两处实现一致」，对「格式理解本身错误」不敏感。唯一独立证据是层 (4) 的 29 条手算期望——它的覆盖面（varint/头/编码/时间/池）不等于全格式。
5. **层 (3) 是子集对照**：GD-001 全量 18 530 条里只有 1 836 条参与字段级配对（导出侧只带被选字段），其余以「无线程字段跳过 1 091 条」等形式显式上报，未做全字段穷举。
6. **1 221 条事件晚于 `header.startNanos + durationNanos`**（最大 1 057 000 ns）：chunk 头的 duration 在封块时写入，不约束事件上界（JDK `Summary`/`ChunkParser` 均不校验）。本轮**只上报不判红**，若 P3 的 Timeline 要按 duration 裁剪视野会踩坑。
7. **工作区未 commit**：`poc/poc-03-jfr` 与 8 份证据文件仍在 `git status` 的暂存/未跟踪态，报告引用的行号与字节数随后续改动漂移；Stage A 出口的唯一门禁轮归档（含 `src_digest`）才能定版。
8. **`FLR\0` 头快照的形态结论限定于 JDK 12+ 的 2.x 文件**：0.9（JDK 8）走的是另一套格式且被显式拒读，不外推。

## 13. 风险分析

| ID | 风险 | 等级 | 处置 |
|---|---|---|---|
| R-23 | **交叉验证循环**：层 (2)(3) 与自研同源，全绿≠格式理解正确 | 高 → **中** | 层 (4) 手算期望 + fresh.jfr（未参与调参）+ two.jfr（负对照，参考实现自己错报我方正确）三重外压；ADR-005 要求 P3 实装时 provenance 三态区分（`native-parser` / `external-tool` / `cross-check`） |
| 新增 | **chunk 级类型表被当文件级**（A6/A7） | 中 → **低** | `by_type` 改 `(chunk,id)` 键 + `table_digest` 判复用 + `MetadataIdCollision` 判红；WP-P3-003/004 实装必须沿用 |
| 新增 | **非法输入上参考实现错报**，把 JDK 当 oracle 会反向污染 | 中 | 报告 §10.5 给出可复现拆分实验；P3 的门禁不得用「与 jfr 工具一致」当唯一验收 |
| 新增 | **证据行夸大检出能力**（A8） | 低 | gate 3 分列 `structural`/`silent` 并加断言；同类问题按「证据必须可证伪」处理 |
| 继承 | JDK 版本覆盖不足（无 11/17/25） | 中 | 环境受限登记，P4 前补验；JDK 8 明确 UNSUPPORTED 而非「待测」 |
| 继承 | 真实自然多 chunk 样本缺失 | 中 | POC-08 用长时录制（≥10 min + `flush-interval`）再试；仍失败则登记为永久限制 |

## 14. 备选方案

若 §6.5 关键条不达标（尤其大文件流式），§6.6 的处置路径已实测可用：

| 方案 | 状态 | 说明 |
|---|---|---|
| **自研 record 解码为主路径** | **已验证，本 PoC 采纳** | 四层全开、18 份损坏样本 0 panic、非法拼接上比参考实现更正确 |
| 外部工具（`jfr print --json` / `RecordingFile`）当主解析器 | 可用作降级 | 本轮已实现并跑通；缺点：依赖 JDK 在位、版本代差（0.9 直接拒读）、非法输入自身崩（`Unknown string encoding -1`） |
| 只解 chunk 头 + 外部工具补事件 | §6.6 预案 | 保留 Parser 契约、核心事件子集先行、非核心显式 `Unsupported`；**不得把外部工具结果冒充自研结果** |
| 第三方 Rust JFR crate | **不可得** | 离线 registry 无该 crate（同 R-22 类问题），不进入候选 |

## 15. 结论

**CONDITIONAL**。理由逐条对应 §22.2 的定义：

- §6.2 十项**全部实装并有断言兜底**（头/chunk/metadata/常量池/事件头/payload+sequence/时间戳/thread/stack trace/method-class）；
- §6.5 六条中 **5 条 PASS**（1/2/3/5/6）、**1 条 NOT_RUN**（4 大文件流式）；追加的层 (4) golden、层 (3) 字段级、chunk 数与总数一致性四条独立门槛亦 PASS；
- 未直接判 PASS 的原因是第 4 条门槛空缺，未判 FAIL 的原因是空缺项属**移交下游**而非本样本失败，且全部 FAIL 判定（two.jfr）已用拆分实验证明为非法输入的负对照。

采用条件（写进 ADR-005 的前置门禁）：POC-08 补上 §6.5 第 4 条 + 内存峰值口径；WP-P3-003/004/005 沿用本轮的 `(chunk, type id)` 键、表摘要复用判定与三类跨 chunk Issue。

## 16. 架构决策建议

1. **主路径改为自研解析**：`parser-jfr` 的 `ir::Producer` 由 `external-tool` 升为 `native-parser`，外部 `jfr print --json` 与 `RecordingFile` 降为 `cross-check` 通道，provenance 三态强制区分（关闭 R-23 的前提）。
2. **类型表按 chunk 作用域建模**，禁止「文件级 name→id」映射进 P3 代码；跨 chunk 的元数据等价性一律用**内容摘要**判定。
3. **跨 chunk 结构问题必须显式 Issue 化**（`FinalChunkMidFile` / `ClockBaseRegression` / `MetadataIdCollision`），不能只体现在门禁红字上——在线导入遇到拼接文件时要能指出「哪两个 chunk 之间、差多少」。
4. **能力矩阵按 JDK 版本落表**：JFR 2.x 已验（JDK 21）、0.9（JDK 8）**显式 UNSUPPORTED** 并在 UI/CLI 给出可读原因，禁止回退成「解析出 0 事件」的静默假成功。
5. **门禁证据纪律沿用 POC-07 的教训**：wall/`ru_maxrss` 这类口径不得跨臂混用；本 PoC 的 gate 3 分列静默接受即为范式。
6. **JDK 不可作唯一 oracle**：涉及格式理解的验收必须绑一份手算 golden（层 (4)），并保留至少一个「未参与调参」的干净样本（本轮为 fresh.jfr）与一个负对照（本轮为 two.jfr）。

---

### 附：证据文件清单（§22.3）

| 文件 | 内容 |
|---|---|
| `poc/reports/data/POC-03-gd001-gates.txt` / `.json` | 主轮完整 console（四层 + 18 份 corpora 分类）与门禁 JSON |
| `poc/reports/data/POC-03-gd001-export.json` | 层 (3) `jdk.jfr.consumer.RecordingFile` 导出（420 128 B，Temurin 21 真实产出） |
| `poc/reports/data/POC-03-golden.txt` | 层 (4) 29 条用例逐条 ok 明细 |
| `poc/reports/data/POC-03-fresh.txt` / `POC-03-multi.txt` / `POC-03-c17.txt` / `POC-03-two.txt` / `POC-03-jdk8.txt` | 各样本独立门禁轮（含 exit code 语义：2=CONDITIONAL、3=显式拒绝、1=FAIL） |
| `poc/reports/data/POC-03-fresh-export.json`（706 363 B） / `POC-03-c17-export.json`（6 349 729 B） | fresh 与 C-17 两条轮的层 (3) `RecordingFile` 导出（分别支撑 3 183/3 183 与 24 930/24 930 字段级全等结论） |
| `poc/poc-03-jfr/corpora/*.jfr`（18 份） | 损坏/截断/边界语料，`make-corpora` 可从 GD-001 重新生成 |
| `poc/poc-03-jfr/golden/*.expected.yaml`（2 份） | 手工字节级期望（层 (4) 唯一独立证据） |
| `poc/poc-03-jfr/java/JfrExport.java` | 层 (3) 对照程序（执行脚本） |
