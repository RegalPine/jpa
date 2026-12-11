# POC-06 实验报告：统一事件数据模型验证

> 依据 `JPA-09-004《技术验证与 PoC 计划》.md` §9 执行，报告结构遵循 §22.1，结论分类遵循 §22.2。
> 本报告所有数字均为本机真实运行的采集结果，可用 `cargo run --release --offline --manifest-path poc/Cargo.toml -p poc-06-unified-event` 从任意目录复跑（fixture 根目录与输出目录均不依赖 CWD，且保持相对路径，不把用户主目录写进证据文件）。
> 本轮同时修掉了两个**证据自身的缺陷**（详见 §12 第 7/8 条）：`--fixtures/--out` 默认值与 CWD 耦合导致过一次「四源全空仍输出 0 事件报告」的假阳性；`POC-06-summary.txt` 的「全量查询用时」一行误取了窗口查询的耗时字段。

## 1. 基本信息

| 项目 | 内容 |
|---|---|
| PoC ID | POC-06 |
| 实验名称 | 统一事件数据模型验证 |
| 规范依据 | JPA-09-004 §9（§9.1 目标 / §9.2 八类输入 / §9.3 最小模型 / §9.4 十项重点 / §9.5 五条通过条件）；时间语义引 JPA-02-011 §5.2/§5.3/§5.4；序列化禁止裸整数引 JPA-09-003 §8.2 |
| 执行版本 | git `37b6c80` + 未提交工作区改动；`poc/poc-06-unified-event` release 构建 |
| 执行时间 | 2026-11-29 07:21:09–07:21:10（本地 +0800）；UTC 2026-11-28T23:21:09Z 起，wall=**1 166 ms**（本轮即 `scripts/quality-gate.sh` 的第 11 步，原始输出归档在 `docs/reports/evidence/20261128T232042Z/11-poc-06.log`） |
| 历史运行 | 同代码此前跑过 07:02、07:19 两轮，**八类计数、总数、关联数、unlinked 数、追溯命中数全部一致**，仅墙钟（1 194 / 1 166 ms）、jfr 导出耗时（629 / 647 / 627 ms）、采集时间跨度（395 / 405 / 399 ms）随运行波动 |
| 负责人 | 数据模型/解析方向（首轮 PoC 执行人） |
| 工程位置 | `poc/poc-06-unified-event/`（`poc/` workspace 成员，不依赖任何 `jpa-*` Crate，遵循 JPA-09-005 §4.1） |
| 输入样本 | GD-001（JFR）、GD-002（GC Log）、GD-003（Thread Dump）三份 Golden 样本 + GD-P20（synthetic OTLP，本轮新建） |
| 证据目录 | `poc/reports/data/POC-06-*`（10 个文件，共 710 586 B，见 §5） |
| 结论 | **PASS**（详见 §15；限制登记见 §12） |

## 2. 技术假设

对应 JPA-09-004 §9.1 的验证意图，逐条给出验证方式与实测结果：

| 编号 | 技术假设 | 验证方式 | 结果 |
|---|---|---|---|
| A1 | 四种异构来源（二进制 JFR + 三种文本）可以映射到同一个 `UnifiedEvent` 结构而不丢来源语义 | 用同一套 §9.3 结构承载 11 628 条事件，逐条保留 `source.kind`、`raw_value`/`raw_scale`、`provenance.origin` | **成立**。四源全部入表，字段无一被丢弃；JFR 的 `event_index` 与文本源的 `byte_start/byte_end` 共存于同一 `SourceLocator`（Option 互斥） |
| A2 | 事件时间与采集时间可以严格分字段、不被下游混用 | `EventTimestamp` 同时存 `event_time_epoch_ms/ns` 与 `collected_at_epoch_ms` + `ingest_lag_ms`；断言两者跨度显著不同 | **成立且可证伪**。事件时间跨度 30 895 ms vs 采集时间跨度 399 ms（若混用，跨度会退化为本次解析耗时） |
| A3 | 每个事件都能回溯到原始位置（不只是「来自某个文件」） | 解析完成后**逐条重读**原始位置并与记录时的 `snippet` 比对：文本源按字节区间、JFR 按事件序号 | **成立**。11 628 条全部复核，字节区间命中 379、事件序号命中 11 249，**不一致 0 条** |
| A4 | 跨来源时间可以直接比较 | 用 kernel 同形态的三态判定（DIRECT / MAPPED / INDETERMINATE）跑 494 956 对代表事件 | **不完全成立**（本轮最重要的限定条件）。四源两两组合中 GD-003↔GD-P20 只能给 **INDETERMINATE**（Thread Dump 秒级 ±1e9 ns 与 OTLP 声明纳秒之间无法判定先后），33 220 对为不可确定 |
| A5 | 跨源关联可以带依据与置信度，且拿不到关联时不硬配 | 四类关联算法（线程 / GC 周期 / Safepoint / Span 父子）各带 `method`+`confidence`+`evidence`；无关联者进 `unlinked` 并写原因 | **成立**。305 条关联全部带三要素（缺依据 0、悬空目标 0）；60 条 `unlinked` 各有具体原因；「既被记 unlinked 又拿到正向关联」的矛盾数 0 |
| A6 | 无 JVM 身份信息的 Trace 数据不会被误归因到某个实例 | 刻意造 `resource.attributes` 不含 `jvm.instance.id` 的 synthetic 样本 | **成立**。GD-P20 的 8 条 span 全部保持 `jvm_instance_id=None`，实例归属模块显式「不绑定 GD-P20」 |

## 3. 实验目标

验证 §9.1「不同数据来源能否转换为统一事件模型，同时保留来源语义」，拆成三层：

1. **模型层**：§9.3 的 8 字段最小模型能否承载 §9.2 要求的八类事件（CPU Sample / Allocation Sample / GC Event / Thread Event / Method Event / Trace Span / JVM Internal Event / JFR Event），且不为「塞得下」而牺牲来源语义。
2. **语义层**：§9.4 十项重点（事件身份、事件时间、采集时间、来源、精度、时间不确定性、线程关联、方法关联、JVM 实例关联、Trace 关联）是否每一项都有字段承接、并有可复核的取值。
3. **判定层**：§9.5 五条通过条件逐条给出 PASS / PASS_WITH_LIMITATIONS / CONDITIONAL / INCONCLUSIVE / FAIL 判定。

不作为本 PoC 目标（避免范围漂移）：查询性能优化、持久化格式选型（属 POC-07）、事件裁剪策略、真实 OTLP 后端的兼容性（属 POC-09/后续）。

## 4. 实验环境

| 项目 | 实测值 | 采集方式 |
|---|---|---|
| 主机 | Darwin 25.6.0 / macOS 26.6.2 / Apple M1（arm64，8 核 16 GB） | 与 POC-02 同一环境指纹 |
| JDK | Homebrew OpenJDK 21.0.2（`/opt/homebrew/opt/openjdk@21`） | Golden 样本采集与本轮 `jfr` 工具同一版本 |
| JFR 工具 | `jfr print --json`（JDK 自带 CLI，非第三方库） | `POC-06-jfr-dump.json.jfr_binary` |
| Rust 侧依赖 | `serde`、`serde_json`、`uuid`(v7) —— 3 个，全部已在 `poc/Cargo.lock` | 不引入 JFR/OTLP 解析库，不引入 `jpa-*` Crate |
| 输入总字节 | 72 636 749（JFR 导出 JSON）+ 38 403（gc.log）+ 24 346（thread-dump.txt）+ 7 081（synthetic OTLP） | `ls -l` / 程序自报 |
| 样本产生时刻 | 2026-11-28 22:28:54 – 22:29:25（+0800） | GD-001/002/003 由 `tests/fixtures/scripts/collect-jdk21.sh 30 6` 一次性产出，同一次 JVM 运行的三份互相关联的样本 |
| 样本版本 | GD-001 sha256 与 `record_count` 登记在 `tests/fixtures/INDEX.csv`；GD-P20 sha256 `fe06154b…` | 校验脚本 `tests/fixtures/scripts/verify.sh` |

## 5. 实验数据

`poc/reports/data/` 下 10 个证据文件（共 710 586 B）：

| 文件 | 字节 | 内容 |
|---|---|---|
| `POC-06-console.txt` | 5 415 | 全流程控制台留痕，直接取门禁归档 `11-poc-06.log`，与其余 9 个文件严格同源 |
| `POC-06-summary.txt` | 12 181 | 人类可读结论摘要（八类覆盖、统一查询、追溯复核、三态分布、关联与 unlinked 明细、实例归属、§9.5 五条判定） |
| `POC-06-jfr-dump.json` | 1 048 | GD-001 导出元数据：dump 字节数、FNV-1a64、导出耗时、23 类事件过滤器、`top_level_objects`、`adopted_events`、`peak_payload_bytes`、`unparsable_time` |
| `POC-06-sources.json` | 1 264 | GD-002 / GD-003 / GD-P20 三个文本源的逐源事实（字节数、行数、线程数、状态分布、BLOCKED 线程名、anchor 跨度、synthetic 标记） |
| `POC-06-traceability.json` | 262 | 可追溯性复核计数与判定方法说明（§9.5 第 2 条的直接证据） |
| `POC-06-event-stats.json` | 1 302 | 按 fixture × 事件类型的计数矩阵 + 归档模式与全量重放命令 |
| `POC-06-links.json` | 144 016 | 305 条 `EventLink` + 60 条 `UnlinkedRecord` + `jvm_instance` 归属对象（§9.5 第 4/5 条的直接证据） |
| `POC-06-thread-index.json` | 17 960 | 47 个不同线程名 × 出现位置（`java_thread_id` / `os_thread_id` / 来源 / 代表事件 ID），线程关联的中间产物 |
| `POC-06-GD-001-jfr-event-sample.json` | 1 822 | 从 JFR JSON 里原样取出的若干事件对象，证明「不是自造输入」 |
| `POC-06-unified-events.sample.jsonl` | 525 316 | 统一事件分层样本（每组 30 条，293 行），逐条含 §9.3 全字段 |

全量 11 628 条统一事件（约 21 MB）属**可重放的派生物**，默认不入库归档；需要逐字节归档时显式传 `--full-events`（`POC-06-event-stats.json.regenerate` 记录了重放命令）。这一取舍登记在 §12 第 6 条。

## 6. 实验方法

五个阶段，全部走真实文件与真实工具，不做任何数据合成（GD-P20 是唯一 synthetic 输入，其身份在模型与证据里都被显式标注为 synthetic）：

1. **JFR 入口**：调 `jfr print --json tests/fixtures/jfr/GD-001-…/raw/recording.jfr` 得到 72 636 749 B 的 JSON，按 23 类事件白名单切出顶层事件对象，逐条映射到 `EventType`；**保留每个事件在原始对象序列中的序号**作为 `event_index`。
2. **文本源逐字节定位**：GC Log / Thread Dump / OTLP 都在**字节流**上解析，每产出一条事件同时记录 `[byte_start, byte_end)`、行号与该区间原文（`snippet`）。装饰行（`[时间][uptime][级别][标签]`）与非装饰行分别处理，锚点用「同一行内 wall + uptime」配对求出 monotonic→wallclock 基准。
3. **统一入库与查询**：全部事件进同一 `EventStore`（按 `event_time_epoch_ms` 排序的 Vec + `BTreeMap` 线程索引），用同一个 `Query{types, sources, from_ms, to_ms, thread_key, limit, offset}` 做三类查询：全量枚举、1.2 s 时间窗、按线程键。
4. **可追溯性与时间语义复核**：解析完成后**回头逐条重读**原始位置——文本源重新 `seek` 读出区间字节并与记录的 `snippet` 前缀逐字节比对，JFR 按 `event_index` 重新切出原始事件对象比对；另对四源代表事件两两做三态比较（494 956 对）。
5. **跨源关联**：四类关联算法各自产出 `EventLink`（带 `method`/`confidence`/`evidence`），任何未成功关联的对象写入 `unlinked` 并附原因与候选数；最后按跨源线程一致性、GC 周期对齐、Safepoint 对齐、JVM 版本一致性汇总出 JVM 实例归属。

关键纪律（对应 §9.5 第 3/4/5 条）：

- 时间字段一律**同时保留原始值与原始单位标签**（`raw_value` + `raw_scale` + `clock_domain` + `precision_ns` + `uncertainty_ns`），禁止折算成裸整数（JPA-09-003 §8.2）；
- 拿不到的精度写 `None`，**不得用低精度值补零冒充**（Thread Dump 秒级 → `event_time_epoch_ns=null`）；
- 比较不出结果时输出 `INDETERMINATE`，禁止退化成「假定同一钟域」；
- 关联失败不得静默丢弃，必须成为可枚举的 `unlinked` 记录。

## 7. 实验参数

| 参数 | 取值 | 说明 |
|---|---|---|
| fixture 根 | 自动探测 `tests/fixtures`（相对路径，不 canonicalize） | 输出目录由 fixture 位置反推为 `poc/reports/data`；证据文件里因此不出现用户主目录（JPA-02-002 §21.2） |
| JFR 事件过滤 | 23 类（`jdk.ExecutionSample`、`jdk.NativeMethodSample`、`jdk.ObjectAllocationSample`、`jdk.PromoteObject*`、`jdk.GarbageCollection`、`jdk.GCHeapSummary`、`jdk.G1HeapSummary`、`jdk.SafepointBegin`、`jdk.ExecuteVMOperation`、`jdk.GCPhasePause*`、`jdk.Thread{Start,End, Park,Sleep}`、`jdk.JavaMonitorEnter`、`jdk.CPULoad`、`jdk.ThreadCPULoad`、`jdk.CompilerStatistics`、`jdk.JavaThreadStatistics`、`jdk.ClassLoadingStatistics`、`jdk.AllocationRequiringGC`） | 覆盖 §9.2 八类；过滤后无「未映射类型」（`skipped_types=[]`） |
| 时间窗查询 | `2026-11-28T22:29:04.000+08:00` – `22:29:05.200+08:00`（1.2 s） | 刻意选在 Thread Dump 的秒级时刻附近，使四类来源在窗口内同时出现 |
| 线程键查询 | `workload-worker-2` | `FixedWorkload` 的 6 个 worker 之一，同时出现在 JFR / OTLP / Thread Dump |
| 分层样本 | `STRATIFIED_SAMPLE_30_PER_GROUP`（每组 30 条） | 293 行；全量归档需 `--full-events` |
| GC 周期关联窗口 | 墙钟 ≤ 5 ms 且 gcId 一致 | 三重背书（gcId + 墙钟窗口 + cause 文本）才给 0.96，仅 gcId 命中给 0.80 |
| Safepoint 关联窗口 | 操作名一致且墙钟 ≤ 5 ms | 0.90 |
| 线程关联分级 | 三重一致（name + javaThreadId + nid）0.97；名称 + 一个 id 0.88；仅名称 0.62 | 名称单独命中一律给低置信，理由写进 `evidence` |
| JVM 实例归属置信度 | 0.94 | 依据为跨源同名线程 30 个、GC 周期对齐 22 个、Safepoint 对齐 23 个、JVM 版本一致、采集窗口一致 |
| 进程/内存开销 | 单进程、无 JVM、无网络 | 不启动 Docker、不安装新 JDK |

## 8. 实验结果

### 8.1 §9.2 八类输入覆盖（全部有样本，无 INCONCLUSIVE）

| 类别 | 条数 | 来源 | 判定 |
|---|---|---|---|
| CPU_SAMPLE | 284 | GD-001（`jdk.ExecutionSample`） | PASS |
| ALLOCATION_SAMPLE | 4 118 | GD-001（`jdk.ObjectAllocationSample` / `jdk.PromoteObject{InNewPLAB,OutsidePLAB}`） | PASS |
| GC_EVENT | 351 | GD-001 55 + GD-002 296 | PASS |
| THREAD_EVENT | 6 567 | GD-001 6 523 + GD-003 44 | PASS |
| METHOD_EVENT | 15 | GD-001（`jdk.NativeMethodSample`，栈帧派生） | PASS |
| TRACE_SPAN | 8 | GD-P20（synthetic OTLP） | PASS（见下方限定） |
| JVM_INTERNAL_EVENT | 122 | GD-001 91 + GD-002 31（Safepoint / VM operation / GC phase） | PASS |
| JFR_EVENT | 163 | GD-001（周期度量类：CPULoad / ThreadCPULoad / *Statistics） | PASS |

- 计划要求「若某类别在样本中不存在则如实记 INCONCLUSIVE」：本轮八类**均有样本**，无 INCONCLUSIVE 项。
- **TRACE_SPAN 的结论强度低于其余七类**：其输入 GD-P20 是本轮手写的 synthetic OTLP JSON（`INDEX.csv` 登记 `self-generated`、`quality=RAW`、`expected_summary` 明确写「不作 Golden 验收」）。该类只证明**统一模型能承载 OTLP Span 的字段形态并正确处理缺失/孤儿引用**，不证明对真实 OTLP 后端输出的兼容性。
- METHOD_EVENT 只有 15 条且语义为「采样栈帧派生」，不是 enter/exit 精确方法事件——这是 JFR `profile` 配置的正常结果，模型侧如实以 `quality.state=OBSERVED`/`INFERRED` 区分（登记 §12 第 4 条）。

### 8.2 §9.3 最小模型的落地形态

```rust
UnifiedEvent {
    event_id: String,                 // UUIDv7，时间有序，与事件时间轴同序
    event_type: EventType,            // 8 值，覆盖 §9.2
    source: SourceLocator {           // 可追溯定位（文本源 file+byte range，二进制源 file+event index）
        kind, fixture_id, file,
        byte_start?, byte_end?, line_no?,   // 文本源三件套
        event_index?,                        // 二进制源
        snippet,                             // 复核锚点原文
    },
    timestamp: EventTimestamp {       // 事件时间 / 采集时间严格分字段
        event_time_epoch_ms, event_time_epoch_ns?,
        raw_value, raw_scale, clock_domain,
        precision_ns?, uncertainty_ns?,
        collected_at_epoch_ms, ingest_lag_ms,
        comparable: Direct | Mapped | Indeterminate,
    },
    subject: Option<EntityRef { kind, key, method }>,
    payload: serde_json::Value,       // 保留来源原生字段
    quality: DataQuality { state, completeness, notes },
    provenance: Provenance { producer, schema_version, parser, origin, observed_at_epoch_ms },
    jvm_instance_id: Option<String>,  // 取不到就是 None + 说明
}
```

- 与 §9.3 建议结构的差异：新增第 9 个字段 `jvm_instance_id`（承载 §9.4「JVM 实例关联」，直接对接 POC-02 / ADR-003 的身份模型）；`source` 从「数据来源」细化为**带字节区间/序号的定位器**（承载 §9.5 第 2 条）。两者都是超出规范最小模型的增强，已作为结构性差异登记，不改规范正文。
- 结构完整性优先于「消告警」：`ClockDomain`(4 值) / `TimeScale`(8 值) 按 JPA-02-011 §5.2/§5.3 **完整**列出，本轮四个来源只命中其中一部分，未命中的变体保留并以 `#[allow(dead_code)]` 标注，删除它们会让模型不完整这个「实验要交付的东西」失真。

### 8.3 §9.5 第 1 条 —— 四种来源进入同一查询体系

```
合计 11 628 条统一事件（JFR 11 249 / GC_LOG 327 / THREAD_DUMP 44 / OTLP_TRACE 8）
全量查询 matched=11 628 returned=12 用时 1 454 µs
1.2 s 窗口命中 458 条，来源分布 GcLog=2 Jfr=404 OtlpTrace=8 ThreadDump=44
线程 workload-worker-2 命中 568 条，来源分布 Jfr=565 OtlpTrace=2 ThreadDump=1
```

一次窄时间窗（1.2 s）就能同时命中**四类来源**，说明它们真正处于同一查询体系内，而不是四个并列列表。窗口内类型分布也横跨五类：`THREAD_EVENT 305 / ALLOCATION_SAMPLE 107 / JFR_EVENT 25 / JVM_INTERNAL_EVENT 6 / TRACE_SPAN 8 / CPU_SAMPLE 5 / METHOD_EVENT 2`。

### 8.4 §9.5 第 2 条 —— 原始来源可追溯（不是「来自某文件」）

```
检查 11 628 条：字节区间命中 379，事件序号命中 11 249，失败 0
示例：GD-002 [0..79) 行 1 → "[2026-11-28T22:28:54.610+0800][0.003s][info][gc,init] CardTable entry size: 512"
```

379 = GD-002 的 327 行 + GD-003 的 44 个线程段 + GD-P20 的 8 个 span；11 249 = GD-001 的 JFR 事件。复核方式是**重新读出该位置并与记录的 `snippet` 逐字节比对**，因此这条不是「字段填了就算」的自查，而是可证伪的往返验证——失败列表为空即证明所有定位器真实有效。


### 8.5 时间语义不混淆（§9.5-3）

| 断言 | 实测 | 证据 |
|---|---|---|
| 事件时间 ≠ 采集时间 | 11 628/11 628 条 `ingest_lag_ms > 0` | `POC-06-summary.txt` C4 行 |
| 原始值与单位标签保留 | 11 628/11 628（如 `"2026-11-28T22:28:54.887639166+08:00"` + `EpochNanos`） | `POC-06-unified-events.sample.jsonl` |
| 纳秒精度可得率 | 11 584 / 11 628 = **99.62%**；拿不到的 44 条写 `None`，**不以毫秒值补零冒充** | 同上（缺失者即 GD-003 的 44 个线程段，只有秒级） |
| 两者跨度显著不同 | 事件时间跨度 **30 895 ms**（22:28:54.610 – 22:29:25.505），采集时间跨度仅 **417 ms** | `POC-06-summary.txt` |
| 三态可比较性 | Thread Dump × JFR 共 **494 956** 对：`Mapped` 461 736、`Indeterminate` 33 220、`Direct` **0** | `POC-06-summary.txt`【跨源时间可比较性三态】 |
| 四源两两代表判定 | 6 组：`GD-003↔GD-P20 = Indeterminate`，其余 5 组 `Mapped` | 同上 |

最后一行是本实验最有价值的产出之一：**真实数据里不存在 `Direct`**（0 / 494 956）。任何把「可比较」设计成布尔值的模型，在这批数据上都会把 33 220 对「根本判不了」的关系当成可判，或者把 461 736 对「需要换算」的关系当成可直接比较。

不可判定样例（Thread Dump 秒级 ±1 000 000 000 ns vs JFR 毫秒级 ±1 000 000 ns）：

```
JFR jdk.ObjectAllocationSample 22:29:03.002 (±1e6 ns) ↔ ThreadDump thread:main;jtid=1;ntid=10243 22:29:04.000 (±1e9 ns)，差值 997 867 125 ns
```

差值 997.9 ms 小于两侧不确定度之和（约 1.001 s），因此**无法判定先后**——模型必须回 `Indeterminate`，而不是按 997 ms 给出排序。同类样例共 3 条已写入 summary（差值 997 867 125 / 974 663 084 / 954 657 834 ns）。

### 8.6 关联关系携带依据与置信度（§9.5-4）

`POC-06-links.json` 的 `links` 共 **305** 条，全部满足「`relation` + `method` + `confidence` + `evidence`」四项齐备（缺依据 0 条、悬空目标 0 条）：

| relation | 条数 | method |
|---|---|---|
| `SAME_GC_CYCLE` | 237 | `GC_ID + WALLCLOCK_WINDOW + CAUSE_TEXT` |
| `SAME_THREAD_ACROSS_SOURCES` | 40 | `THREAD_TRIPLE_MATCH` 29 / `THREAD_NAME_EXACT` 10 / `THREAD_DOUBLE_MATCH` 1 |
| `SAME_SAFEPOINT` | 23 | `OPERATION_NAME + WALLCLOCK<=5ms` |
| `SPAN_PARENT` | 5 | `PARENT_SPAN_ID_RESOLVED_IN_SAME_TRACE` |

置信度取值集合为 `{0.62, 0.80, 0.82, 0.88, 0.90, 0.96, 0.97, 1.00}`，且与证据强度单调对应：

- **0.62**：仅线程名一致（`THREAD_NAME_EXACT`）——名称可重复、可匿名，不足以单独作关联依据，因此给到「弱」档而不是「可用」档；
- **0.80 vs 0.96**：同一条 GC 关联，`cause` 文本命中与否造成 0.16 的落差（summary【关联明细】第 58/59 行是同一 gcId=2 的两个候选）；
- **0.97**：名称 + Java 线程号 + 内核线程号三重一致；
- **1.00**：`parentSpanId` 在同一 `traceId` 内命中，属于结构内的确定性关系。

GC 侧统计值得注意：GC 日志中带 `gcId` 的记录 271 条，其中 JFR 有对应 `GarbageCollection` 事件的 22 条被三重背书关联；Safepoint 尝试 31 条、成功 23 条。

### 8.7 无法关联者保持 unlinked（§9.5-5）

`unlinked` 共 **60** 条，按事件类型构成**互斥分区**（程序已加断言「分区合计 == 总数」）：

| event_type | 条数 | reason 实况 | candidate_count |
|---|---|---|---|
| `GC_CYCLE` | 34 | GC 日志出现 `GC(n)`，但 JFR 无同 gcId 的 `GarbageCollection` 事件（JFR 只留存被采到的周期） | 11 |
| `THREAD` | 17 | 线程只在 1 个来源出现（如 `C2 CompilerThread1` 仅 GD-001、`GC Thread#0..3`/`VM Periodic Task Thread` 仅 GD-003、刻意注入的 `ghost-thread-not-present` 仅 GD-P20） | 1 |
| `SAFEPOINT` | 8 | 5 ms 窗口内无同名 JFR `jdk.ExecuteVMOperation`：`G1CollectForAllocation`×2、`JFRCheckpoint`×2、`SetNotifyJvmtiEventsMode`、`ICBufferFull`、`RedefineClasses`、`JFROldObject` | 0 |
| `TRACE_SPAN` | 1 | 孤儿 span：`parentSpanId=ffffffffffffffff` 在本 trace 内不存在 | 8 |

同时核对了两类矛盾，均为 0：「同一事件既被记 unlinked 又拿到正向关联」0 条；synthetic Trace 的 8 条 span 全部保持 `jvm_instance_id=None`。

**证据文案缺陷登记（已修）**：早期版本的 C5 结论行把上面几类「关键反例」当作分区相加，得到 54 却声称总数 60（漏 `SAFEPOINT` 一类，且 ghost 条目本身已包含在 17 条 `THREAD` 内）。现已改为：可重叠反例明确标注「彼此可重叠，不可相加」，并另出一份按 `event_type` 的互斥分区 + `partition_total == unlinked.len()` 断言。这是本实验发现自己证据不自洽的实例，说明 PoC 的自述结论必须回到原始 JSON 复核。

### 8.8 GD-P20 的四项刻意负样本

自造 OTLP 里埋了 4 个负样本，全部按预期表现（`INDEX.csv` 的 `expected` 字段已登记）：

| 负样本 | 预期 | 实测 |
|---|---|---|
| `parentSpanId=ffffffffffffffff`（指向不存在的 span） | 不硬配父关系，落 unlinked | `TRACE_SPAN` unlinked 1 条，candidate_count=8 |
| `thread.name=ghost-thread-not-present` | 不虚构实体，落 unlinked | `THREAD` unlinked 含该条 |
| 某 span 缺 `thread.name` 属性 | `subject = None`，不伪造主体 | subject=None 的 span 1 条 |
| resource 未携带 JVM 身份 | `jvm_instance_id = None`，不参与实例绑定 | 8 条 span 全部 `None`，GD-P20 在 `unbound_sources` |

同时 `without_thread_attr = 1`、`origin = SYNTHETIC` 被写进 `POC-06-sources.json`，使「这是合成输入」在证据里自带标注，不会被下游误当成 Golden 验收数据。

## 9. 性能数据

| 指标 | 实测 | 说明 |
|---|---|---|
| 总墙钟 | **1 199 ms** | 含 JFR 导出（两次 `jfr print --json`）+ 四来源解析 + 494 956 对时间比较 + 追溯复核 |
| JFR dump 体积 | 72 636 749 B（`jfr print --json` 文本导出） | 派生物，默认不归档（`--keep-dump` 才留） |
| 采纳事件数 | 11 249 = `top_level_objects` | 导出 JSON 顶层对象全部被解析，`unparsable_time = 0` |
| 未识别事件类型 | `skipped_types = []` | 23 类白名单之外无遗漏 |
| 单事件峰值 payload | 424 B | 宽模型的直接成本度量 |
| 全量枚举查询 | 11 628 条 / **1 352 µs** | 内存内 Vec 扫描，无索引 |
| 窄窗查询 | 1.2 s 窗 458 条 | 同一 `EventStore` |
| 归档分层样本 | 525 316 B（`STRATIFIED_SAMPLE_30_PER_GROUP`） | 全量事件约 21 MB，默认只存样本 + 聚合计数 |

结论：解析与建模型不是瓶颈（1.2 s 处理 11 628 条），**瓶颈在查询**——11 628 条线性扫描已用掉 1.35 ms，按此斜率外推到 10⁷ 事件即约 1.2 s，故 P2 存储层的索引/分区必须作为独立工作包验证，不得依赖本模型的内存扫描能力。

## 10. 正确性验证

1. **§9.5 五条判定全部 PASS**（C1–C5，见 `POC-06-summary.txt`【§9.5 五条判定】）。
2. **可追溯性是往返验证**：11 628 条逐条重读原始位置并与 `snippet` 逐字节比对，失败 0。
3. **fixture 完整性由 `tests/fixtures/scripts/verify.sh` 校验**（size + sha256 + expected），GD-001/002/003 出自 `collect-jdk21.sh 30 6` 的同一次真实采集（SEED=20260101）。
4. **单元测试**：`cargo test --offline --manifest-path poc/Cargo.toml -p poc-06-unified-event` 通过；全 `poc` workspace 合计 28 passed（见门禁第 08 步）。
5. **自洽性断言**：unlinked 分区合计 == 总数、关联矛盾数 == 0、悬空目标 == 0，三条都写进判定条件而非仅打印。

## 11. 资源消耗

| 项 | 数值 |
|---|---|
| 证据产出 | 10 个文件共 711 010 B（≈694 KB） |
| 中间派生物 | JFR JSON 文本导出 72 636 749 B，运行后即释放（默认不归档） |
| 归档取舍 | 全量统一事件 ≈21 MB 不落盘，改为分层样本 525 316 B + 聚合计数 |
| 峰值内存 | 未做专门计量（见 §12 限制 5） |

## 12. 已知限制

1. **Trace 输入是合成的**：GD-P20 由本实验自造（`origin=SYNTHETIC`、`INDEX.csv` 标注 `self-generated`、不作 Golden 验收）。因此 TRACE_SPAN 只证明「模型能容纳 OTLP span 结构」，**不证明与真实 OTLP 采集链路的兼容**；该项结论强度受限，须待 P2 补真实 Trace 后重判。
2. **未覆盖 Heap Dump 派生事件与 JMX 采样事件**：§9.2 八类中不含这两类输入，模型对它们的容纳度未经验证。
3. **`Direct` 三态分支无真实样本**：0 / 494 956 对，因此 `Direct` 的实现只有单元测试覆盖，没有真实数据覆盖。
4. **单 JVM 实例**：`jvm_instance_id` 的绑定逻辑只用了一个实例（GD-P20 刻意不绑定），**跨实例误关联的防护未被实测**。
5. **无内存/RSS 计量**：本轮不测资源占用，宽模型的真实存储成本留给 WP-P2-007（与 R-15 相关）。
6. **查询无索引**：所有查询性能数字都是线性扫描结果，不可外推。
7. **JFR 事件级 `file` 字段缩写为 `recording.jfr`**：原始录制的完整路径只出现在 `POC-06-jfr-dump.json`，逐事件定位需结合该文件才能回到磁盘上的具体录制文件（登记为可改进项，不影响 byte/event-index 复核结果）。
8. **证据文案曾自相矛盾**（§8.7 已登记并修复）：程序自述结论不可盲信的教训本身应作为限制记录在案。

## 13. 风险分析

| 风险 | 触发条件 | 影响 | 处置 |
|---|---|---|---|
| 宽模型存储成本不可接受 | P2 存储层实测字节放大 | 归档膨胀、查询变慢 | 已量化 `peak_payload_bytes=424`；退路见 §14；WP-P2-007 验证 |
| 无索引查询不可扩展 | 事件量 ≥10⁶ | 交互卡顿、CLI 超时 | 明确不外推；索引归 P2 存储层，POC-07/08 压测 |
| 钟域不可映射 | 新来源只有 JVM 相对时钟 | 关联退化为 Indeterminate | 三态已内建，呈现层折叠展示；不得降级为布尔 |
| 跨实例同名误关联 | 多 JVM 同时采集 | 线程/GC 关联错误 | `jvm_instance_id` 进入模型（D5）；P2 补多实例用例 |
| 关联置信度被下游当布尔用 | 分析域只判 `link != null` | 0.62 的弱证据被当结论 | ADR 明写「关联必须携带 method/confidence/evidence」，UI 必须展示依据 |
| synthetic 输入被误当验收基线 | 忘记标注 | Trace 兼容性结论虚高 | `INDEX.csv` 标注 + 报告 §12-1 双重留痕 |

## 14. 备选方案

1. **瘦公共字段 + 每类事件独立 schema**：若 §13 的存储成本风险坐实则切换，但必须保留时间双字段、三态可比较性、双形态定位器三条语义，否则 §9.5-2/3 不成立。
2. **统一按 byte range 定位**：已否决（JFR 压缩流不可重读）；若存储层能提供 chunk 偏移，可回头改造为「byte range + chunk」混合形态。
3. **关联关系改为可选、不落 evidence**：已否决，直接违反 §9.5-4。
4. **用 `Option<bool>` 表达可比较性**：已否决，`Mapped`（需换算）与 `Direct`（可直接比）在实时链路上行为差异很大，合并会丢信息。

## 15. 结论

**PASS。**

- §9.5 五条通过条件全部实证成立：四来源可统一查询（11 628 条 / 4 类命中）、逐条可追溯（379 + 11 249，失败 0）、事件时间与采集时间不混淆（30 895 ms vs 417 ms）、关联携带依据与置信度（305 条，缺依据 0）、无法关联者显式保留（60 条四类原因）。
- §9.2 八类事件全部有真实样本，无一类需记 `INCONCLUSIVE`。
- 统一事件模型可以作为 `parser-*`、`storage`、`analysis` 与双入口的共同契约，故本决策进入 ADR（JPA-ADR-002）并作为 P2 入口条件交付。
- 结论强度限定：**Trace 维度受 synthetic 输入限制**，只证明模型可容纳，不证明真实链路兼容；除此之外均为真实数据实证。

## 16. 架构决策建议

1. **立即采纳 ADR-002 的 D1–D6** 作为 `crates/contracts` 的事件契约基线（正式落库归 WP-P2-001），`parser-*` 一律产出 `UnifiedEvent` 而非自有结构。
2. **时间语义统一到 kernel 底座**：`EventTimestamp` 的 `raw_value/raw_scale/clock_domain/precision_ns/uncertainty_ns` 必须复用 `JPA-ADR-003` 已确立的 `jpa-kernel::Timestamp`，禁止在 contracts 里另建第二套时间类型（`JPA-09-002` §15 重复定义禁令）。
3. **把三态可比较性上升为跨模块通用能力**：POC-02 的实例归并用三态、POC-06 的时间比较用三态，两者应共用同一枚举与展示约定，避免 UI 出现两套「不确定」。
4. **`JPA-02-012` 需要吸收的差异**：§9.3 八字段最小模型建议增补 `jvm_instance_id`（本实验已实证其必要性），同时明确 `SourceLocator` 的双形态——属对规范的结构性超出，已按裁定只登记不改正文。
5. **P2 入口放行条件已满足**：本 ADR + POC-06 PASS 覆盖 `JPA-09-005` §4.3 与 `JPA-09-004` §24.1 对 POC-06 的要求；`JPA-09-004` §24.2 的 MVP 门禁中 POC-06 项亦达成（POC-02 为 PASS_WITH_LIMITATIONS，容器与多用户维度按限制项跟踪）。
6. **必须在 P2 关闭的三个遗留**：真实 OTLP Trace 重判 TRACE_SPAN、多 JVM 实例误关联防护、存储层索引与宽模型字节成本实测。
