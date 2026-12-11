# JPA-ADR-002：统一事件模型

- **状态**：ACCEPTED（待用户复核）
- **日期**：2026-11-29
- **决策者**：数据模型方向（首轮 PoC 执行人）
- **依据 PoC**：POC-06（结论 **PASS**），报告 `poc/reports/POC-06-实验报告.md`，原始证据 `poc/reports/data/POC-06-*`（10 个文件，共 711 010 B）
- **关联**：JPA-09-004 §9（§9.1 目标 / §9.2 八类 / §9.3 最小模型 / §9.4 十项重点 / §9.5 五条通过条件）；JPA-02-011 §5（时间语义与可比较性）；JPA-02-012（统一性能数据模型）；JPA-02-002 §21.1/§21.2（不可伪装、证据脱敏）；JPA-ADR-001（执行模型，进度/取消通道承载事件）；JPA-ADR-003（JVM 实例身份，事件的 `jvm_instance_id` 归属）
- **要素完整性**：按 JPA-09-004 §23.1 九要素记录（背景 / 待解决问题 / 可选方案 / 实验结果 / 最终选择 / 选择理由 / 负面影响 / 替代路径 / 决策状态）
- **门禁位置**：JPA-09-005 §4.3 把本 ADR 列为 **P2 入口条件**；JPA-09-004 §24.1 把 POC-06 列为架构门禁项

## 1. 决策背景

JPA 的输入天然是异构的：JFR 二进制记录、GC 文本日志、Thread Dump 文本、OTLP Trace JSON，未来还有 Heap Dump 派生事件与 JMX 采样。分析域（CPU/GC/线程/锁/内存/Trace）要在同一套查询与关联语义上工作，就必须先回答「一条事件是什么」。

如果各解析器各自定义事件结构，会直接触发 JPA-09-002 §15 明令禁止的重复定义（多个模块各自定义时间单位、各自定义 Evidence、各自实现关联）。因此事件模型属于核心数据模型决策，必须在写 `parser-*` 之前定稿并留 ADR。

难点不在字段数量，而在四条语义约束：

1. **事件时间 ≠ 采集时间**。同一批数据的事件时间跨度约 30 s，而解析器把它们读进来的耗时只有几百毫秒；两者混用会让时间轴退化为「本次解析耗时」。
2. **跨来源时间不可直接比较**。Thread Dump 只有秒级时间戳，JFR 是毫秒/纳秒级，强行比较会产出虚假的先后关系。
3. **可追溯性是硬要求**。§16.3 明确「解析结果无法追溯到原始数据」不得判 ACCEPTED，因此每个事件必须能回指到文件内的具体位置。
4. **关联不是布尔量**。跨来源关联必然存在「证据不足」的情形，模型必须允许「不确定」与「无关联」作为一等公民，而不是默认硬配。

POC-06（JPA-09-004 §9）用真实 Golden Dataset 验证上述四点是否可被一个模型同时承载。

## 2. 待解决问题

| 编号 | 问题 | 判定口径 |
|---|---|---|
| Q1 | 四种来源能否进入同一套事件结构与同一套查询 | §9.5-1：一次窄时间窗查询能否命中全部 4 类来源 |
| Q2 | 事件能否逐条回溯到原始位置 | §9.5-2：文本源 file+byte range；二进制源 file+event index；重读比对 |
| Q3 | 事件时间与采集时间能否在模型层面不混淆 | §9.5-3：分字段、保留原始值与单位、两者跨度显著不同 |
| Q4 | 跨来源时间不可比较时如何表态 | §9.4/§9.5：三态可比较性，不得退化为布尔 |
| Q5 | 关联关系能否携带依据与置信度 | §9.5-4：method + confidence + evidence 齐备率、目标真实存在 |
| Q6 | 无法关联者是否被丢弃或硬配 | §9.5-5：显式 unlinked 记录 + 原因 |
| Q7 | 八类事件（§9.2）能否被同一模型容纳 | 逐类是否有真实样本、缺失者是否如实记 INCONCLUSIVE |
| Q8 | 事件能否归属到某个 JVM 实例 | ADR-003 的 `jvm_instance_id` 能否作为事件字段并被跨来源绑定 |

## 3. 可选方案

### 3.1 事件结构

| 方案 | 说明 | 评估 |
|---|---|---|
| E1 每来源一套结构 + 分析层做适配 | 解析器最省事 | 否决：直接违反 JPA-09-002 §15，关联/查询逻辑会在每个分析域重复实现 |
| E2 通用 KV（`{type, map<String,Value>}`） | 单一结构 | 否决：丢失类型与单位约束，`JPA-09-003` §8.2 禁止裸整数；追溯无处安放 |
| **E3 统一结构 + 来源专有 payload** | 公共字段强类型，来源差异收进 `payload` | **采用**：公共语义（时间/主体/来源/质量/溯源/追溯）统一，扩展性保留 |

### 3.2 时间字段

| 方案 | 说明 | 评估 |
|---|---|---|
| T1 单个 `timestamp` + 采集时间另存 | 简单 | 否决：无法表达精度与不确定度，跨来源比较必出错 |
| **T2 事件时间/采集时间分字段，且带 raw_value + raw_scale + clock_domain + precision + uncertainty** | 对齐 JPA-02-011 §5.1 | **采用** |
| T3 全部归一化到纳秒 UTC | 便于排序 | 否决：抹掉原始尺度后无法回答「这个秒级值本来只有秒精度」 |

### 3.3 可比较性

| 方案 | 说明 | 评估 |
|---|---|---|
| C1 布尔 `comparable` | 简单 | 否决：把「需要换算」和「根本判不了」混为一谈 |
| **C2 三态 `Direct / Mapped / Indeterminate`** | 可比较 / 已映射可比较 / 不可确定 | **采用**，与 ADR-003 的 `Timestamp::compare` 三态一致 |

### 3.4 追溯定位器

| 方案 | 说明 | 评估 |
|---|---|---|
| **L1 双形态定位器**（文本源 byte range(+line)，二进制源 event index） | 按来源物理形态选择 | **采用** |
| L2 一律 byte range | 统一 | 否决：JFR 是压缩流，事件的字节区间既不可重读也不可复现 |
| L3 一律 event index | 统一 | 否决：文本日志按序号定位会在换行/编码差异下漂移 |

## 4. 实验结果

POC-06 真实运行（macOS 26.6.2 / Apple M1 / Homebrew openjdk 21.0.2；归档轮本地 07:34:31，wall **1 199 ms**，即 `scripts/quality-gate.sh` 第 11 步，原始输出 `docs/reports/evidence/20261128T233344Z/11-poc-06.log`）：

| 检查 | 结果 | 对应问题 |
|---|---|---|
| 四来源载入 | 11 628 条统一事件（JFR 11 249 / GC Log 327 / Thread Dump 44 / OTLP Trace 8），非空来源 4/4 | Q1 |
| §9.2 八类覆盖 | CPU_SAMPLE 284、ALLOCATION_SAMPLE 4 118、GC_EVENT 351、THREAD_EVENT 6 567、METHOD_EVENT 15、TRACE_SPAN 8、JVM_INTERNAL_EVENT 122、JFR_EVENT 163 —— 八类全部有真实样本，**无一类需记 INCONCLUSIVE** | Q7 |
| 统一查询 | 全量枚举 11 628 条用时 1 352 µs；1.2 s 窄窗命中 458 条且覆盖 4 类来源；按线程键 `workload-worker-2` 命中 568 条覆盖 3 类来源 | Q1 |
| 可追溯性复核 | 逐条重读原始位置并与记录的 `snippet` 比对：文本源 byte range 命中 **379**、二进制源 event index 命中 **11 249**、失败 **0** | Q2 |
| 事件时间 vs 采集时间 | 11 628/11 628 满足 `ingest_lag_ms > 0`；原始值与单位标签保留率 11 628/11 628；纳秒精度可得 11 584/11 628（拿不到写 `None`，不以毫秒补零冒充）；事件时间跨度 **30 895 ms** 对采集时间跨度 **417 ms** | Q3 **关键量化结果** |
| 跨来源可比较性三态 | Thread Dump × JFR 共 494 956 对：`Mapped` 461 736、`Indeterminate` 33 220、**`Direct` 0 对**；四源代表事件两两判定 6 组中 `GD-003↔GD-P20 = Indeterminate`，其余 Mapped | Q4 **关键结果** |
| 关联 | 305 条关联全部带 `relation + method + confidence + evidence`（缺依据 0、悬空目标 0）；线程 40 / GC 周期 237 / Safepoint 23 / Span 5；置信度取值集合 {0.62, 0.80, 0.82, 0.88, 0.90, 0.96, 0.97, 1.00} | Q5 |
| 无关联者 | 显式 unlinked **60** 条，互斥分区 {GC_CYCLE 34, SAFEPOINT 8, THREAD 17, TRACE_SPAN 1}，每条带 `reason` 与 `candidate_count`；「既被记 unlinked 又拿到正向关联」的矛盾 0 条 | Q6 |
| JVM 实例归属 | 绑定 `["GD-001","GD-002","GD-003"]`，confidence 0.94；`GD-P20`（synthetic OTLP，resource 未带 jvm 身份）**刻意保持 `jvm_instance_id=None`** | Q8 |
| §9.5 五条 | C1–C5 **全部 PASS** | — |
| 实验过程中发现并修复的证据缺陷 | ① `POC-06-summary.txt` 曾把「全量枚举用时」误取为窗口查询的耗时（打印 79 µs，真实 1 352 µs）；② C5 结论文案曾把可重叠的反例列举相加（54）去解释总数 60，漏了 SAFEPOINT 一类。两者均已在程序内修正并加断言（分区合计 == 总数） | — |

## 5. 最终选择

**采用 E3 + T2 + C2 + L1。**

### D1 事件结构（写入 `jpa-kernel` / 后续 `contracts`）

`UnifiedEvent` 落九字段：`event_id`、`event_type`、`source`、`timestamp`、`subject: Option<EntityRef>`、`payload`、`quality`、`provenance`，并**在 §9.3 八字段之上增补 `jvm_instance_id: Option<JvmInstanceId>`**（差异已登记，理由见 D5）。

- `source` 承载来源种类 + fixture/文件标识 + 采集会话，`provenance` 承载 `schema_version`（含 JDK 版本串）与生产者/解析器版本 —— 对齐 `JPA-02-002` §8.4 的五类版本。
- `quality` 承载 `Confidence`/`Severity` 之外的事件级质量标记，使「解析降级」可被下游看到而不是被静默吞掉。
- `subject` 为 `Option`：并非所有事件都有实体主体（如 `jdk.CheckPoint`），无主体必须显式为 `None`，不得伪造。

### D2 时间：分字段 + 完整语义

`EventTimestamp` 十字段：事件时间侧 `raw_value`/`raw_scale`/`clock_domain`/`precision_ns`/`uncertainty_ns`，采集时间侧独立字段 + `ingest_lag_ms`，以及 `comparable` 三态。**序列化必须带单位与时间尺度标签，禁止裸整数**（`JPA-09-003` §8.2/§8.3）。拿不到纳秒就写 `None`，绝不用毫秒值补零冒充。

### D3 可比较性：三态而非布尔

`ComparableState { Direct, Mapped, Indeterminate }`。本轮 494 956 对里 `Direct` 为 0 —— 即真实数据中**不存在**「同一钟域同一尺度可直接比较」的情形，全部要靠映射；而 33 220 对根本不可确定。布尔字段在这两种情形下都会给出错误指导。

### D4 追溯：双形态定位器

`SourceLocator` 用互斥 Option 同时支持「文本源 byte range + 行号 + snippet」与「二进制源 event index」，并保留 `snippet` 作为逐字节复核锚点。复核结果 379 + 11 249 命中、0 失败，因此该定位方式可作为 `parser-*` 的统一契约。

### D5 关联与无关联同为一等公民

- `EventLink { from_event, to_event, relation, method, confidence, evidence }` —— 六项齐备是硬性约束，缺依据的关联不进模型。
- `UnlinkedRecord { event_id, event_type, reason, candidate_count }` —— 「找不到」必须落盘，`candidate_count` 让下游能区分「一个候选都没有」与「有 11 个候选但证据不足」。
- 增补的 `jvm_instance_id` 之所以必要：305 条关联全部发生在**同一实例内**，若模型不带该字段，跨实例的线程同名/GC 序号重复就会被误关联。GD-P20 保持 `None` 正是该字段有效性的反证。

### D6 synthetic 输入的结论强度限定

`GD-P20` 为自造 OTLP JSON（登记于 `tests/fixtures/INDEX.csv` 第 15 行，标注 `self-generated`/synthetic，**不作 Golden 验收**）。因此 TRACE_SPAN 一类证明的是**模型可容纳**，不证明**与真实采集链路的兼容**；该项在 P2 由 POC 补真实 Trace 后重新判定。

## 6. 选择理由

1. **五条通过条件全部实证**（§9.5 C1–C5 PASS），且不是靠缩小样本：11 628 条真实事件、494 956 对时间比较、逐条可追溯复核 0 失败。
2. **不确定性可传递**。三态可比较性 + unlinked 记录 + `Option<subject>` 使「不知道」在模型里保留原样，符合 `JPA-02-002` §21.1「不可把未知伪装成已知」。
3. **追溯形态贴合物理现实**。文本按字节区间、二进制按事件序号，二者都由 `snippet` 提供二次校验，避免了唯一标识缺失时无法复核。
4. **与 ADR-001/ADR-003 闭合**。事件流走 `ProgressSink` 同一通道；`jvm_instance_id` 由 ADR-003 的 UUIDv7 身份提供，两处三态语义（时间可比较性 / 归并判定）保持同构。

## 7. 负面影响

1. **公共字段变宽**：九字段 + 十字段时间结构，单事件元数据开销显著（`peak_payload_bytes` 424，归档分层样本 525 316 B 对全量约 21 MB）。存储层需要专门压缩/列式化对策（WP-P2-007）。
2. **全量枚举是线性扫描**：11 628 条 1 352 µs 可用，但这是内存内 Vec 扫描，**不构成对 10⁶~10⁷ 事件的性能保证**；索引由 P2 存储层负责，本决策不外推性能结论。
3. **`Mapped` 依赖钟域换算假设**：本轮把各来源时间统一到 epoch 墙钟；若来源只有 JVM 相对时钟（uptime），映射会退化为 `Indeterminate` —— 这是设计使然，但意味着部分关联在实时采集场景下拿不到。
4. **`jvm_instance_id` 增补字段**扩大了 §9.3 的最小模型，属于对规范的**超出**，需规范侧确认（已登记为结构性差异，不改规范正文）。
5. **证据文案曾经自相矛盾**（§4 最后一行的两处缺陷）：说明「程序自述结论」不可盲信，PoC 的判定必须逐条回到原始 JSON 核对。已在 C5 加断言降低复发概率，但无法根除。

## 8. 替代路径

- **若存储层证明九字段宽模型代价过高**：退化为「公共瘦字段 + 每类事件独立 schema（Parquet 风格）」，但必须保留 D2/D3/D4 的三条语义，否则 §9.5-2/3 直接不成立。
- **若真实 Trace 无法提供 jvm 身份**：`jvm_instance_id` 保持 `None` 并禁止跨实例关联（本轮 GD-P20 即按此规则执行），不得按名称猜测归属。
- **若 `Indeterminate` 在 UI 侧造成困扰**：仍不得在数据层降级为布尔；改由呈现层折叠展示（`JPA-06-001` 侧解决）。
- **重新开启条件**：出现下列任一情形需重开本决策 —— ① 新增来源的钟域无法映射到 epoch 墙钟；② POC-07/08 证明宽模型开销不可接受；③ 补做真实 OTLP 采集后 TRACE_SPAN 结论强度需重新判定；④ `JPA-02-012` 对事件模型给出不同的最小字段集。

## 9. 决策状态

- **状态**：ACCEPTED（待用户复核）。
- **生效范围**：`crates/kernel` 已有类型（`Timestamp`/`Confidence`/`Severity`/`Provenance`）继续作为字段底座；`UnifiedEvent` 本体当前只在 `poc/poc-06-unified-event/src/model.rs` 实现，正式落 `crates/contracts` 归 **WP-P2-001**。
- **门禁影响**：本 ADR 满足 `JPA-09-005` §4.3 的 P2 入口要求；POC-06 PASS 满足 `JPA-09-004` §24.1 架构门禁与 §24.2 MVP 门禁中的 POC-06 项。
- **未闭环项**：① `JVM_INTERNAL_EVENT` 的细分类型表仍不完整（本轮按 23 类 JFR 事件过滤实现）；② synthetic Trace 的结论强度限定；③ 大规模查询性能（P2 存储层）。
- **复现命令**：
  ```bash
  cargo test --offline --manifest-path poc/Cargo.toml -p poc-06-unified-event   # 7 passed（全 poc workspace 为 28 passed）
  cargo run --offline --release --manifest-path poc/Cargo.toml -p poc-06-unified-event
  # 需要逐字节归档全量事件时追加 --full-events；需要保留 JFR dump 时追加 --keep-dump
  ```
