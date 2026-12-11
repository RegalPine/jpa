# POC-05 实验报告：CPU Profile 解析验证（三臂输入 → 统一 Profile 模型）

> 依据 `JPA-09-004《技术验证与 PoC 计划》.md` §8 执行，报告结构遵循 §22.1，结论分类遵循 §22.2，证据要求对应 §22.3。
> 本报告所有数字均为本机真实运行结果。主轮复跑命令（产物写回 `poc/reports/data/`，路径不含用户主目录）：
>
> ```bash
> # 有夹具轮（三臂：JFR 真实样本 + 合成 collapsed + 手工变体）
> cargo run --release --offline --manifest-path poc/Cargo.toml -p poc-05-profile -- run \
>   --json poc/reports/data/POC-05-result.json --console poc/reports/data/POC-05-console.txt
> # 无外部输入轮（门禁的「夹具缺席也必须能证明解析行为」档）
> cargo run --release --offline --manifest-path poc/Cargo.toml -p poc-05-profile -- selftest
> ```
>
> 本轮的实质进展不是「collapsed 解析器写完了」，而是**推翻了七个自以为正确的前提**（§8.6）：
> 「复用已验收的 POC-03 就等于复用产品能力」是假的（§10.1）、「事件名带 `period` 就是采集器声明的采样周期」是假的（§10.3）、
> 「不崩溃且产出样本」的臂级 PASS 掩盖了面级缺口（§8.2）。每一条都有可证伪的实测支撑。

## 1. 基本信息

| 项目 | 内容 |
|---|---|
| PoC ID | POC-05 |
| 实验名称 | CPU Profile 解析验证（async-profiler collapsed / JFR ExecutionSample → JPA Profile 统一模型） |
| 规范依据 | JPA-09-004 §8（§8.1 目标 / §8.2 三臂输入 / §8.3 十二解析面 / §8.4 五类采样语义 / §8.5 六条通过条件）；语义口径 JPA-02-003 §18；判定用语 JPA-09-001 §16.5 |
| 执行版本 | git HEAD `f35bc41` + 未提交工作区改动（`poc/poc-05-profile` 为本轮新建，尚未 commit，见 §12 第 8 条） |
| 执行时间 | 2026-12-01（UTC 收口见 `POC-05-result.json` 的 `meta.started_utc`） |
| 工程位置 | `poc/poc-05-profile/`：**7 个源文件 5 098 行**（`lib 62 / model 1 018 / collapsed 971 / jfr 718 / semantics 333 / report 1 516 / main 480`）+ `fixtures/handcrafted/`（5 份手工变体 + `README.md`） |
| 测试规模 | `cargo test -p poc-05-profile`：**51 lib 全绿 + 1 ignored 取证用例**；`cargo fmt --check` 与 `cargo clippy --all-targets -- -D warnings` **均 clean** |
| 依赖纪律 | crate 内**自含实现**，零 path 依赖产品 crate（`crates/*`）；只复用同 workspace 的 `poc-03-jfr`（PoC 间工具复用，先例 POC-08→POC-07）；外部依赖仅 `serde` + `serde_json` |
| 负责人 | 数据基础设施方向（P4 入口门禁） |
| 结论 | **CONDITIONAL**（§15；§8.5 六条**全部成立**、无一条 FAIL，但 §8.2 第一臂 NOT_RUN + §8.3 有面级缺口，故不得写 PASS；限制见 §12） |

## 2. 技术假设

对应 §8.1「不同 CPU Profile 数据源能否统一转换为 JPA Profile 模型」，逐条给验证方式与实测结果：

| 编号 | 技术假设 | 验证方式 | 结果 |
|---|---|---|---|
| A1 | async-profiler 的 collapsed 文本可由自研行解析器转成统一 `Sample` | GD-P12（17 行）+ 5 份手工变体逐行解析，产出与 golden 表头对账 | **成立**：17 行 → 17 样本 / 权重 385 / 深度 1~50，与 `tests/golden/profile/GD-P12.yaml` 表头逐项一致（§8.5） |
| A2 | JFR `jdk.ExecutionSample` 与 collapsed 落到**同一个** `Sample` 类型（多来源一契约） | 两臂各自构造 `model::Sample`，比对栈来源/权重语义/线程归属字段 | **成立**：同一类型，差异由 `FrameOrigin`/`StackOrigin`/`ThreadAttribution`/`WeightSemantics` 四个显式字段承载，无需第二套模型（§8.5-1 gate #1 PASS） |
| A3 | collapsed 尾列权重可无损保留原始单位与解释方式 | `raw` 原文留存 + `unit_inferred` 标记 + `is_valid`/`summable_with` 判据 | **成立，但单位只能判为推断**：文本无单位字段 ⇒ `unit_inferred=true`，声明值来自 `meta.yaml` 而非文本（§8.5-2 gate #2 PASS） |
| A4 | 采样间隔可由事件字段直接读出（Configured） | GD-S02 的 `jdk.ActiveSetting` 全量扫描 + 与实测中位数交叉 | **不成立（本轮推翻）**：`name` 只是短名 `period`，归属事件类在未解析的 `id`→`ActiveSettingDescriptor` 里；`period=1000 ms` 有 8 条且分属多个事件类，与实测中位 11.45 ms 矛盾。本臂只能给 **Actual**（§10.3） |
| A5 | 线程归属可直接沿用 POC-03 的 `thread_struct()` | 真实 GD-S02 上取线程字段并计数 | **不成立（本轮推翻）**：POC-03 候选集是 `eventThread/thread/newThread/parentThread`，**漏了 `sampledThread`**；而 `jdk.ExecutionSample` 用的正是 `sampledThread` ⇒ 复用即得 `唯一线程 0`（§10.1） |
| A6 | 采样语义可由字段名/事件名判定 | 与 `jdk.ThreadState` 实际取值对照 | **不成立（本轮推翻）**：真实取值是 `STATE_RUNNABLE`（带前缀），按 `RUNNABLE` 匹配全不命中，旧判定阶梯会把它推成 **Off-CPU**——把 CPU 录制判成墙钟外的另一类（§10.2）。§8.4 明令「不能只根据字段名称判断其含义」，本轮据此改成状态直方图 + 归属明确的设置 + 冲突时站证据 |
| A7 | 一个臂的输入缺席只是「少一条证据」，不影响其它面 | 面级（facet-level）状态与臂级（arm-level）状态分别统计 | **不成立（本轮修正）**：collapsed 有 **4 个面属于「格式表达不了」**（Sample Type / Sampling Interval / 会话信息 / 真实内联 marker）。只出臂级 PASS 会掩盖它，故新增 `FacetStatus::NotExpressible` 并落到面级（§8.2） |
| A8 | 质量计数「多一处统计 = 更严谨」 | 逐来源比对 `QualitySummary` 与 `SamplingLoss` 的计数来源 | **不成立（本轮推翻）**：两处都累加会把 GD-P12 的 99 个不可走栈帧报成 198（§10.4）。改为**单一所有权**：截断/不可走归来源侧 `SamplingLoss` 一次性给出 |
| A9 | 真实 JFR 样本足以验证聚合与差分的多样性 | 统计 JFR 臂的唯一栈链数与帧数 | **不成立（本面对 POC-10 直接有害于想当然）**：GD-S02 是固定热循环，10 371 样本只有 **3 条唯一栈链**、平均恰好 5 帧（§10.5）。真实数据证明的是「映射正确」，**聚合正确性必须由 GD-P12 的合成栈承担** |
| A10 | 样本数与唯一栈链数是两个可区分的量 | 逐来源计算 `sample_count` 与 `distinct_stack_count` | **成立且已测出差异**：7 个来源中 **3 处不相等**（jfr 10 371 vs 3、hc-03 6 vs 4、hc-04 3 vs 2）；`invocation_count` 恒为 `None` 且带产品文案原因（§8.5-3 gate #3 PASS） |
| A11 | CPU 与 wall-clock 不混用可由模型守卫拒绝 | 真实文件对（GD-S02 JFR CPU × GD-P13 wall）调 `may_sum_with` | **成立**：拒绝并给出 2 条独立理由（`profile_type` 不同 + 权重语义不同）；同型相加放行（§8.5-4 gate #4 PASS） |
| A12 | 内联帧与物理栈帧可区分 | 显式 marker 约定（`inline.` / `native.` / `kernel.` / `[unknown]`）+ 同栈混排变体 | **部分成立**：模型侧可区分（gate #5 CONDITIONAL），但 `jdk.types.Frame` **没有内联字段**、async-profiler 未采集 ⇒ 真实采集器的内联可用性仍未验证（§12 第 3 条） |

## 3. 实验目标

1. **解析层**：把 §8.3 十二个面逐面出状态，且**区分「没解析出来」与「这个格式根本表达不了」**——后者必须写成 `NotExpressible` 并指名补位臂。
2. **语义层**：按 §8.4 给五类采样语义一个**不依赖字段名**的判据（状态直方图 / 归属明确的采集设置 / 名字线索冲突时站证据），并把判据的输入证据全部打印出来供人工复核。
3. **可证伪层**：§8.5 六条逐条判红，每条都带「在什么输入下会翻红」的负例；负对照（故意声明成别的 Profile 类型的夹具）不参与主体裁决、单独列表。

**不作为本 PoC 目标**：Self/Total 聚合与火焰图（POC-10 / §13）、在线采集 `ProfilerAdapter`（P7 `collector-profiler`）、产品 crate 的任何改动（Stage 0 纪律：PoC 与产品代码**共享数据、不共享代码**）。

## 4. 实验环境

| 项目 | 实测值 | 采集方式 |
|---|---|---|
| 主机 | Apple M1（arm64）/ 8 核 / 16 GB / macOS 26.6.2 | `uname -m` |
| Rust | rustc 1.99.1（`poc/rust-toolchain.toml` 固定）；`--release --offline` | `rustc --version` |
| JDK（夹具来源） | **Temurin OpenJDK 21.0.13.1**（arm64），JFR chunk version 2 | `GD-S02/meta.yaml`（`jdk_distribution` / `jdk_version`） |
| async-profiler | **本机不可得**（无二进制、无网络）⇒ §8.2 第一臂记 **NOT_RUN** | `command -v profiler` 失败；不以合成产物冒充 |
| 离线约束 | 全程无网；零新增外部 crate（`serde` / `serde_json` 已在 poc workspace 缓存内） | `Cargo.toml` |
| 磁盘 | 本轮新增夹具 860 B + 152 B + 5 份变体（< 1.1 kB），无大规模文件 | `ls -l`（P3 D-49/R-37 预算纪律：复用已入库 JFR，不新采） |

## 5. 实验数据

§8.2 要求的三臂，实际到位情况（指纹全量存 `poc/reports/data/`）：

| 臂 / 样本 | 大小 B | sha256 前 8 | 覆盖的 §8.3 面 | 备注 |
|---|---|---|---|---|
| ① **async-profiler 真实产物** | — | — | — | **NOT_RUN**：无二进制无网络（§12 第 1 条）。**不作通过前置**，但整体结论因此不得写 PASS |
| ② **GD-S02** `tests/fixtures/jfr/GD-S02-jdk21-darwin-arm64-cpu/raw/recording.jfr` | 388 314 | `c7864c31` | Session / Recording / Sample / Weight / Sample Type / Interval / Thread / Stack / Frame / Java Frame | 真实 JDK 21 产物，INDEX.csv 标 **VERIFIED**；全事件 13 722 条，`jdk.ExecutionSample` **10 371** 条（与 meta.yaml `expected_summary` 一致），`jdk.CPULoad` 28 条 |
| ③ **GD-P12** `tests/fixtures/profile/GD-P12-jdk21-macos-aarch64-cpu/raw/cpu.collapsed` | 860 | `366eb413` | Sample / Weight / Stack / Frame / Native Frame / Inline Frame | Stage 0.1 合成，覆盖 §13.2 九类栈形态；权威期望表 `tests/golden/profile/GD-P12.yaml` |
| ③ **GD-P13** `tests/fixtures/profile/GD-P13-jdk21-macos-aarch64-wall/raw/wallclock.collapsed` | 152 | `d1eefdc6` | （wall 侧）Weight 单位/语义 + 异型不相加 | 期望表 `GD-P13.yaml`（含差分四态负例）；**帧名空间与 GD-P12 不相交**，用于证「不是靠名字判型」 |
| ③ **hc-01-inline-native** | 382 | — | Native / Inline / Java Frame | 7 样本 / 0 缺陷 / marker 帧 6；同栈混排 `inline.` 与物理帧 |
| ③ **hc-02-truncated-unwalkable** | 134 | — | Stack（截断/不可走） | 4 样本 / 0 缺陷 / marker 帧 3；`[unknown]` 计入不可走而非丢弃 |
| ③ **hc-03-thread-prefix** | 304 | — | Thread（`-t` 形态） | 6 样本 / 0 缺陷 / 唯一线程 4；样本数≠栈链数（6 vs 4）的正例 |
| ③ **hc-04-malformed** | 206 | — | 降级路径 | 3 样本 / **6 缺陷** / 丢弃行 6；无权重、非数值、负数、空帧名 |
| ③ **hc-05-wall-clock** | 343 | — | §8.4 负对照 | 7 样本 / 权重 2 350 ms；故意声明 wall，与主体不同型 |

## 6. 实验方法

**三臂 + 判据镜像 + 字段取证**，证据分三级明写：

| 层 | 手段 | 独立性 | 结论权重 |
|---|---|---|---|
| (1) | `collapsed.rs` 行解析（六级证据：结构证据决定认领，marker 优先于启发式） | 无 | 被测对象 |
| (2) | `jfr.rs` 复用 `poc-03-jfr` 解码 → `model::Sample`；线程字段用本 crate 的候选集（不改已验收的 POC-03） | 与被复用 PoC 同源 | 映射正确性证据 |
| (3) | `model.rs` **镜像 JPA-02-003 §18 的结构级守卫**（`summable_with` / `is_valid` / `identity_is_admissible` / `is_direct_observation` / `counts_are_consistent` / `may_sum_with` / `qualifies_for_thread_conclusion`） | 与产品 domain 同语义、独立实现 | 判据一致性；产品侧接线时以 `crates/domain` 为唯一入口 |
| (4) | `tests/golden/profile/*.yaml` 表头 + `meta.yaml` 声明 | **独立**（Stage 0.1 人工构造已知栈） | 唯一能证伪「解析器把夹具读成别的数」的证据 |

执行动作：`run` 装载三臂并出 §8.3 面表 + §8.4 裁决 + §8.5 门禁 + golden 对账；`selftest` 只跑内置字符串（夹具全缺时门禁仍可判红，验证「无外部输入也锁得住行为」）。JSON 与 console **同源生成**（同一 `Poc05Report`），路径统一 redact 成 `$HOME`。

**取证机制（本轮新增）**：`JfrArm.field_probe` 把「这一臂到底给了哪些字段、值类型是什么」打进输出（§8.4 的每个推断都必须能回溯到字段实形），`settings` 保存 `(名称, 值, 归属事件类)` 三元组而非二元组——**归属不明就不许当声明用**。实测取证行：

```
字段实形 jdk.ExecutionSample: sampledThread:struct, stackTrace:struct, state:string
字段实形 jdk.ActiveSetting:   eventThread:struct, stackTrace:null, id:long, name:string, value:string
字段实形 jdk.CPULoad:         jvmUser:float, jvmSystem:float, machineTotal:float
```

## 7. 实验参数

| 参数 | 值 | 依据 |
|---|---|---|
| collapsed 认领证据 | 每行 `f1;…;fn weight` 且权重可解析（结构证据） | JPA-07-004 §6.1 六级识别；**只认领 collapsed**，`html` 不碰（§12 第 6 条偏差） |
| 帧形态判定优先级 | 显式 marker > 命名启发式 | §18.4-6 推断帧不得伪装直接采集；启发式一律落 `InferredFrame` |
| 线程候选集 | `sampledThread / eventThread / thread / newThread / parentThread` | 产品 `parser-jfr/src/event.rs:60` 的并集（§10.1 的教训） |
| 状态词表 | 运行态 `JVM_RUNNING/RUNNABLE/AT_NATIVE`；非运行态 8 个；**先剥 `STATE_` 前缀**；词表外单独计数 | §8.4「不按字段名判定」+ GD-S02 实测形态 |
| 采样周期口径 | 归属明确的 `*period*` 设置 ⇒ `Configured`；否则相邻样本实测中位 ⇒ `Actual`；都无 ⇒ `Unknown` | 拒绝用不可归属声明伪造 `Configured` |
| 权重合计累加 | 从 `0.0` 显式 fold，不用 `Sum` | `std` 的 `f64: Sum` 以 `-0.0` 起步，空样本集会打印「权重合计 -0」 |
| 负对照处置 | 与主体声明类型不同的夹具**不进主体裁决**，单独列表 | §8.4 要求证据一致才判型；混入会让裁决恒为 `Unknown` |
| 门禁判红 | 任一 FAIL ⇒ 整体 FAIL；有 NOT_RUN / 面级非 Observed / golden 不一致 ⇒ 最多 CONDITIONAL | §22.2；golden 不一致直接压成 FAIL（§8.5） |

## 8. 实验结果

### 8.1 主轮（三臂，`run`，退出码 2）

```
[      NOT_RUN] async-profiler-binary    二进制不可得（无网络、无本地安装）
[         PASS] jfr-execution-sample     GD-S02/recording.jfr：全事件 13722 条，jdk.ExecutionSample 10371 条，
                                         唯一线程 4，最大深度 6，栈截断 0，无栈 0
[         PASS] collapsed-text           GD-P12/raw/cpu.collapsed：17 行 → 17 样本（缺陷 0），
                                         权重合计 385，深度 1~50，线程前缀=false，时间戳前缀=false
[         PASS] hand-crafted             hc-01 7样本/0缺陷/marker6 | hc-02 4/0/3 | hc-03 6/0/0 | hc-04 3/6/0 | hc-05 7/0/0
采样间隔：kind=Actual 值=11450875ns 实测中位=11450875ns（配对 10367）
语义裁决：CpuSampling（basis=Inferred）
```

### 8.2 §8.3 十二解析面（面级状态，非臂级）

| # | 面 | 面级 | collapsed 臂 | JFR 臂 | 备注 |
|---|---|---|---|---|---|
| 1 | Profile Session | **Partial** | NotExpressible | Observed | 会话级信息只能由 JFR 侧给；文本一次导出即一会话，id 由调用方赋 |
| 2 | Recording | Observed | Partial | Observed | JFR 边界由 chunk 头给；产品侧对应 `entity_store/jfr.rs` 已落地的映射 |
| 3 | Sample | Observed | Observed | Observed | 两臂同一 `model::Sample` ⇒ §8.5-1 的直接证据 |
| 4 | Weight | Observed | Observed | Observed | 五要素齐备（值/单位/语义/来源/原文），文本来源标 `unit_inferred=true` |
| 5 | Sample Type | Observed | **NotExpressible** | Observed | 文本无事件类型字段；`raw_type=jdk.ExecutionSample` 只记录不解释 |
| 6 | Sampling Interval | Observed | **NotExpressible** | Observed | `kind=Actual 声明=11450875ns 实测中位=11450875ns 配对 10367` |
| 7 | Thread | Observed | Partial（0 线程，一律 `Mapped`） | Observed（4 线程 `Direct`，`virtual=Some(false)`） | `Mapped` 不具线程级结论资格 ⇒ 计入 unattributed |
| 8 | Stack | Observed | Observed（1~50，`ReconstructedFromText`） | Observed（最大深度 6，`DirectCapture`） | **两臂帧序相反**（JFR leaf→root 已翻转为 root→leaf） |
| 9 | Frame | Observed | Partial（`MethodFrame` 2 / `NativeFrame` 2 / `UnknownFrame` 99） | Observed（51 854 帧带 descriptor，**100%**，未解析 0） | §18.1-5：无 descriptor ⇒ 身份不可采纳 |
| 10 | Native Frame | Observed | Observed（marker `inline.` 2 / `native.` 2 + `[kernel]` 形态） | Partial（本文件 Java 帧 100%，native 需 async-profiler） | JFR CPU 采样不含原生栈是**采集器能力边界**，非解析缺陷 |
| 11 | Java Frame | Observed | Partial（FQN 命名习惯 ⇒ `InferredFrame`） | Observed（class/method/descriptor/line 四要素） | 差异由 `inline_status` + `method_reference` 显式承载 |
| 12 | Inline Frame | **Partial** | Observed（`inline.` marker 命中 4 ⇒ `RecoveredInlineFrame`） | **NotExpressible**（无内联标记字段） | async-profiler 臂 NotRun ⇒ 本面是判 CONDITIONAL 的直接原因 |

**面级统计**：Observed 10 / Partial 2（#1、#12）；臂级 `NotExpressible` 4 处（collapsed #1/#5/#6、JFR #12）。selftest 轮为 **3 个面在至少一臂上 NotExpressible**。

### 8.3 §8.4 五类采样语义（判据不靠字段名）

| 类型 | 本轮是否出现 | 判据（实测） |
|---|---|---|
| CPU Sampling | **是（主体）** | JFR 侧 `state` 直方图：`STATE_RUNNABLE` 10 371 次占 **100.0%**，运行态合计 10 371 / 非运行态 0 / 词表外 0 |
| Wall-clock Sampling | 是（负对照） | GD-P13 + hc-05 声明为 wall（`Millisecond` + `WallTimeEstimate`），与主体不同型 ⇒ 相加被拒 |
| Allocation Sampling | 否 | 判据预留（分配采样必须有「事件权重=分配量」类证据），本轮无输入 ⇒ 不写结论 |
| Lock Sampling | 否 | 同上；GD-S06 是 lock 场景但未纳入本臂（§12 第 5 条） |
| Off-CPU Sampling | 否（且**明确拒绝误判**） | 非运行态合计为 0 ⇒ 不判 Off-CPU；词表外取值非空时判 `Unknown` 而非 Off-CPU |

裁决输出：`profile_type=CpuSampling basis=Inferred overridden_name=None`，口径原文随结论一起打印（「CPU 样本数不等于 CPU 占用率；样本反映的是采样时刻的执行栈，不是调用次数或耗时总和」）。`basis` 未达 `Declared` 的原因见 §12 第 2 条。

### 8.4 §8.5 六条通过条件

| # | 通过条件 | 判定 | 实测依据 |
|---|---|---|---|
| 1 | 不同来源映射到统一模型 | **PASS** | collapsed 17 条 + jfr 10 371 条落到同一 `model::Sample`；栈来源分别标 `ReconstructedFromText` / `DirectCapture` |
| 2 | Weight 保留原始单位与解释方式 | **PASS** | 全部权重 `is_valid`；collapsed 原文 `raw` 非空；文本来源 `unit_inferred=true`（17 条） |
| 3 | Sample Count 与 Invocation Count 严格区分 | **PASS** | `invocation_count` 恒 `None` 且带原因；样本数≠栈链数的事实被度量到 **3 处** |
| 4 | CPU Profile 与 Wall-clock Profile 不混用 | **PASS** | 真实文件 `hc-05-wall-clock` 与 JFR(CPU) 相加被拒，理由 2 条（profile_type 不同 / 权重语义不同）；同型相加放行 |
| 5 | Inline Frame 与物理栈帧可区分 | **CONDITIONAL** | marker 命中 4 次即可区分（同栈内 `RecoveredInlineFrame` 与 `InferredFrame` 并存）；但真实工具的内联 marker 形态未验证，JFR 亦无内联字段 ⇒ 结论限于「模型能表达」而非「采集器给了」 |
| 6 | 丢样和采样偏差能被记录 | **PASS** | 全部 7 个来源的 `SamplingLoss` 均留有证据；**丢样计数一律 `None` 而非 0**（采集器沉默时填 0 就是说谎） |

**gate #1 的诚实性处置**：只有单臂有输入时判 **NOT_RUN** 而非 FAIL——「输入缺席」不等于「判据被证伪」。本轮 JFR 臂到位，故为 PASS。

### 8.5 Golden 表头对账（Stage 0.1 数据集 ↔ 本轮解析器）

```
GD-P12    样本 17 / 权重 385 / 最大深度 50 / 声明类型 CpuSampling        —— 一致
GD-P13    样本 7  / 权重 2350 / 最大深度 3 / 声明类型 WallClockSampling  —— 一致
```

任一项不一致 ⇒ 本轮结论**强制降为 FAIL**（`golden_check` 逐项报 `profile_type` / `total_weight` / `stack_count` / `depth_max` 四维）。这一步的意义：POC-10 与产品回归 `analysis-cpu/tests/golden_aggregation.rs` 要用**同一批** golden 当唯一真相，此处若已分叉必须当场响。逐帧 Self/Total 的深层对账属 POC-10（§13.5），本轮不越界。

### 8.6 本轮推翻的七个前提（摘要，细节见 §10）

1. 复用已验收 PoC 的代码 ≠ 复用产品能力（线程字段候选集，§10.1）
2. `ThreadState` 带 `STATE_` 前缀，不剥就是错的语义结论（§10.2）
3. `ActiveSetting.name` 是短名，`period` 一词多主，不可当采集器声明（§10.3）
4. 质量计数两处累加 = 双计（§10.4）
5. 「样本多」≠「栈多样」，真实热循环只有 3 条唯一栈链（§10.5）
6. wall 夹具的单位是毫秒，配 `SampleCount` 语义即非法权重（§10.6）
7. 臂级 PASS 会掩盖面级 NotExpressible（§8.2）

## 9. 性能数据

`--release` 三轮（本机冷启后连跑，单位 s）：

| 命令 | 轮 1 | 轮 2 | 轮 3 | 说明 |
|---|---|---|---|---|
| `run`（含 JFR 臂） | 0.72 | 0.23 | 0.23 | 后两轮为准（轮 1 含页缓存冷启） |
| `selftest`（无夹具） | 0.01 | 0.01 | 0.01 | — |
| `run --jfr /tmp/none.jfr`（JFR 臂缺席） | 0.02 | — | — | 用于归因 |

吞吐口径：`run` 总耗时 0.23 s，其中 JFR 侧 388 314 B / 13 722 事件 / 10 371 样本的解码 + 建模占绝大部分（JFR 臂缺席时 0.02 s）。collapsed 侧 860 B / 17 行的解析在本轮规模下不可测（< 1 ms），**故本轮不声称解析吞吐**——吞吐与内存上界属 POC-08（已 PASS）与 Stage 3 的 `resource_budget` 测试范围。

## 10. 正确性验证

### 10.1 线程归属：复用 POC-03 会得到「唯一线程 0」

实测 GD-S02 的 `jdk.ExecutionSample` 字段实形是 `sampledThread:struct`，而 POC-03 的 `thread_struct()` 候选集是 `["eventThread","thread","newThread","parentThread"]`——**不含 `sampledThread`**。首轮直接复用后果：10 371 条样本全解不出线程、`per_thread_ts` 为空 ⇒ 实测周期也拿不到，而 `attribution` 却被硬编码成 `Direct`（为线程级结论**伪造资格**）。

处置：本 crate 内自带候选集（含产品 `parser-jfr/src/event.rs:60` 已支持的 `sampledThread`），并且 `attribution` 改为**依实际证据**推导（三者全无 ⇒ `Unattributed`）。**不改已验收的 POC-03**（改动面纪律）。修复后：唯一线程 4，归属 `Direct`，`virtual=Some(false)`。

产品侧复核结论：`crates/parser-jfr` 已支持 `sampledThread`，此坑**未落在产品代码**，但它是「PoC 复用陷阱」——Stage 2 的 collapsed 映射若照抄 PoC 侧代码就会退化，故写进 §16 建议。

### 10.2 语义判定：前缀与词表外

`jdk.ThreadState` 真实取值 `STATE_RUNNABLE`。旧判定阶梯里 `RUNNABLE` 不命中 ⇒ 运行态 0、非运行态 0 ⇒ 落入 `else if running == 0 ⇒ OffCpuProfiling`，**把 CPU 录制判成 Off-CPU**。修复三处：剥 `STATE_` 前缀归一化；词表外取值单独计数并参与判定；阶梯改为「一个都不认得 ⇒ `Unknown`」优先。三个用例锁住：`real_jfr_state_prefix_still_means_cpu`、`unknown_state_vocabulary_refuses_to_become_off_cpu`、`no_state_evidence_yields_unknown_not_cpu`。

### 10.3 采样周期：拒绝伪造 `Configured`

GD-S02 有 60 条 `jdk.ActiveSetting`，其中 `period` 取值 10 种（`beginChunk`×22、`everyChunk`×11、`1000 ms`×8、`endChunk`×6、`10 s`×4、`30 s`×4 …）。`period=1000 ms` 与实测中位 **11.45 ms** 矛盾 ⇒ 说明它不属于 `jdk.ExecutionSample`。归属信息在未解析的 `id`→`ActiveSettingDescriptor`（POC-03 把 `id` 解成 `long`，不支持常量池引用回溯）。

处置：`settings` 改成三元组带归属；`build_interval` **只认归属明确**的声明；60 条不可归属声明聚合成一条书面 issue（不静默丢弃，也不刷屏）。本臂最终 `kind=Actual`，`period_ns=11_450_875`（配对 10 367）。用例 `setting_without_owner_is_not_a_declared_period` 锁住。

### 10.4 质量双计

首轮报告把 GD-P12 的「无法走栈帧」报成 **198**（真实为 99）——`QualitySummary::from_samples` 与 `loss_of_collapsed` 各累加了一次。处置：确立**单一所有权**（截断栈/不可走帧归来源侧 `SamplingLoss` 一次性给出），并把该事实写成注释与用例。

### 10.5 真实样本的栈多样性只有 3 条

`#[ignore]` 取证用例 `probe_real_chains` 打印 GD-S02 的唯一栈链：

```
distinct=3 total=10371
10369  java/lang/Thread.run;java/lang/Thread.runWith;MvpWorkload$2.run;MvpWorkload.access$400;MvpWorkload.hotRoot
   1   java/lang/Thread.run;java/lang/Thread.runWith;MvpWorkload$2.run
   1   …;MvpWorkload.hotRoot;MvpWorkload.hotMid
```

结论：这是**夹具本身的事实**（固定热循环），不是解码缺陷——10 369 条同栈、4 线程、平均恰好 5 帧、51 854 帧全部带 descriptor。它对本 PoC 无伤（映射正确性已被证明），但对 POC-10 是硬约束：**聚合/Self-Total 的正确性只能靠 GD-P12 的合成栈验证**，真实 JFR 样本只能验「不崩、不丢、数对得上」。

### 10.6 wall 夹具的单位与语义必须配对

首轮 gate #2 FAIL：`wall_opts()` 用 `Millisecond` + `SampleCount`，`unit_is_compatible` 直接判非法（毫秒不是计数）。`GD-P13/meta.yaml` 明写「weight = 墙钟毫秒」⇒ 语义应是 `WallTimeEstimate`。修复后 7 样本全部 `is_valid`。这条同时是 Stage 2 的硬约束：**单位与语义必须成对声明，缺一即非法**，不允许解析器替用户补。

## 11. 资源消耗

| 命令 | 峰值 RSS | 说明 |
|---|---|---|
| `selftest` | 4.15 MB | 无夹具、纯内置字符串 |
| `run --jfr /tmp/none.jfr` | 4.21 MB | collapsed + 手工变体，JFR 缺席 |
| `run`（三臂） | 255 MB | 与上两项差值 ⇒ **≈250 MB 全部来自 JFR 臂** |
| 对照：`poc-03-jfr run` 同一文件 | 501 MB | 整文件全量驻留（13 722 事件 + 常量池 + 原始 payload） |

**这是本轮最重要的量化警告**：388 KB 的 JFR 文件换来 250 MB 驻留（≈640×），来自「一次性全量解码 + 全部事件驻留 + 建模期 `clone`」，而不是 Profile 模型本身（10 371 条 `Sample`）。产品侧 Stage 2 必须走 `parser-core::BatchWriter` 流式交付 + `ParsedRecord → domain` 的零拷贝映射，**不得把 PoC 的装载方式带进产品**；这条已列入 §16 建议第 4 条与 Stage 3 `resource_budget.rs` 的断言动机。

## 12. 已知限制

1. **§8.2 第一臂 NOT_RUN**：本机无 async-profiler 二进制也无网络。本轮全部 collapsed 语义证据来自合成/手工文本，**只能证明格式解析与模型映射成立，不能证明真实采集器的字段填法**（含内联 marker 的真实形态、`-t`/`-d` 输出的确切排版、native 栈表达）。
2. **语义 `basis=Inferred`，未达 `Declared`**：采集参数不可得，`profile_type` 只能来自文件外部声明（`meta.yaml`）或 JFR 状态直方图观测。产品侧接线后，声明来源必须是解析器入参（`CollapsedOptions` 等价物），不得由分析层猜。
3. **Inline 面只证「模型能表达」**：`jdk.types.Frame` 无内联标记字段；真实内联证据需 async-profiler 或 `-g`/`--inline` 形态产物。
4. **采样周期只能 `Actual`**：`ActiveSetting` 归属需解析 `id`→`ActiveSettingDescriptor` 常量池引用，POC-03 未支持。产品侧 `parser-jfr` 若同样不解析，则「声明周期 vs 实测周期」的冲突检测在 CPU 页不可用（Stage 2 复核项）。
5. **wall / allocation / lock 三类语义无真实样本**：GD-P13 是合成文本，GD-S06（lock 场景）未纳入本臂。五类语义里本轮**只实测了两类**（CPU 真、wall 合成）。
6. **native 帧只有 marker 约定证据**：真实 JVM native 栈未采集。
7. **真实 JFR 样本栈多样性极低**（3 条唯一链，§10.5），不足以覆盖聚合形态矩阵。
8. **本轮代码未 commit**（`poc/poc-05-profile` 为工作区新增），Stage 0.4 收口时一并提交。

## 13. 风险分析

| 风险 | 触发信号 | 对本轮结论的影响 | 预防/处置 |
|---|---|---|---|
| 把合成 collapsed 当真实采集器产物 | async-profiler 臂 NOT_RUN | 直接决定 CONDITIONAL（非 FAIL） | 报告明写「只证格式解析」；门禁 21 跑通即算通过，不冒充 PASS |
| PoC 复用已验收代码导致能力误判 | §10.1 的线程字段 | 已在首轮暴露并修复 | PoC 侧字段名候选集必须显式列出并打印取证行 |
| 语义判定被字段名牵着走 | §10.2/§10.3 | 若未修复会把 CPU 判成 Off-CPU、伪造 Configured 周期 | 判据只用可观测证据 + 归属明确声明；三/四个用例锁死负例 |
| 大文件内存失控 | §11 的 640× 驻留 | 不影响本轮判定，**影响 Stage 2/3 设计** | 产品侧流式 + 零拷贝映射；`resource_budget` 断言峰值随键基数而非样本数 |
| golden 与解析器默默分叉 | 表头对账任一项不一致 | 立即 FAIL（§8.5 机制） | `run` 内置对账；POC-10 与 `analysis-cpu` 复用同一批 golden |
| 质量计数双计 | 同一事实两处累加 | 已修复 | 单一所有权纪律（§10.4） |

## 14. 备选方案

| 方案 | 取舍 | 结论 |
|---|---|---|
| 直接复用 `crates/domain::profile` + `data-access` 映射跑本 PoC | 省事，但违反 Stage 0 纪律「PoC 与产品代码共享数据、不共享代码」，且产品 crate 尚未有 parser-profile | **不采用**；改为镜像守卫判据（`model.rs`），产品接线后以 domain 为唯一入口 |
| 用 `jfr` 命令行工具导出文本再解析 | 与产品路径（自研解码）不同构，证明不了真实链路 | **不采用**；只作 POC-03 层 (2) 的一致性对照，已验收 |
| 从网络获取 async-profiler 补第一臂 | 本机无网络；且门禁要求全程 `--offline` | **不可行**；记 NOT_RUN 并降 CONDITIONAL |
| 用 `quick-junit`/外部 yaml crate 解析 golden | 违反「零新增外部依赖」 | **不采用**；`GoldenHeader::parse` 只取顶格 `key: value`，40 行手写 |
| 把 collapsed 也判成 `Declared` 语义（信任 `meta.yaml` 即声明） | 会让「文本自证」与「外部声明」混为一谈 | **不采用**；`basis` 保持 `Inferred` 并写明缺口 |

## 15. 结论

**CONDITIONAL**（§22.2「满足条件后可采用」；口径等同计划所称 **PASS_WITH_LIMITATIONS**——主要目标达成、限制逐条披露）。

- §8.5 **六条通过条件全部成立**（五条 PASS、一条 CONDITIONAL），**无一条 FAIL**。
- §8.3 **十二个面全部有结论**：Observed 10、Partial 2、面级 NotExpressible 4 处并各自指名补位臂。
- §8.4 **五类语义的判据不依赖字段名**，本轮实测覆盖 CPU（真实）与 wall（合成）两类，其余三类明确写「无输入、不下结论」。
- §8.2 **三臂缺一**（async-profiler NOT_RUN）⇒ **不得写 PASS**，这是本报告的诚实性底线。
- 进入 POC-10 / Stage 1 的**前置条件已满足**：真实 JFR 样本可映射、collapsed 结构证据可认领、golden 数据集与解析器已对账一致、语义守卫判据已在 PoC 侧验证可用。

**门禁语义**：退出码 0=PASS、2=CONDITIONAL 均算通过；本轮 `run` 与 `selftest` 均返回 **2**。

## 16. 架构决策建议

1. **`parser-profile` 只认领 collapsed**（+ 可选 stack 多行格式）。`DataFormat::CpuProfile` 现登记了 `html` 扩展名（`parser-core/src/descriptor.rs:65`）——若本轮不实现 html，`ParserDescriptor` 必须**显式声明未支持**，并在 P4 清单登记偏差（否则违反 §4.3 能力属实）。
2. **映射统一放 `data-access`**，`parser-profile` 不得依赖 `domain`；线程字段候选集在**产品侧**必须保持 `sampledThread/eventThread/thread`（现状已对），并**新增约束**：`ThreadAttribution` 只能由「实际取到的字段证据」推导，禁止在 `Some/None` 分支里硬写 `Direct`（`entity_store/jfr.rs:345` 的形态需在 Stage 2 复核）。
3. **采样周期两口径并存**：`Configured`（需归属明确的设置）与 `Actual`（相邻样本中位）都进模型，且保留「声明 vs 实测不一致」的显式事实。若产品侧也无法解析 `id`→`ActiveSettingDescriptor`，则 CPU 页不得展示「采集器声明周期」。
4. **流式是硬要求**：388 KB → 250 MB 的实测驻留（§11）证明「全量装载 + 建模期 clone」不可用于产品；Stage 2 必须经 `BatchWriter` 流式，栈走独立 `STACK_TRACE` 批量通道（`entity_store/jfr.rs:340` 已登记同一限制）。
5. **权重单位与语义成对声明**：`unit_is_compatible` 的拒绝必须来自解析器入参校验，不允许解析器替用户补默认语义（§10.6）。
6. **质量计数单一所有权**：`SamplingLoss` 由来源侧一次性给出，`QualitySummary` 只汇总不重复累加（§10.4）。产品侧 Stage 2.3 的四维质量检测沿用此纪律。
7. **POC-10 的输入约束**（由 §10.5 直接推出）：聚合与火焰图的正确性期望表**必须以 GD-P12/GD-P13 为准**；真实 GD-S02 只用于「规模/稳定性/数对得上」验证。POC-10 报告须照此分工，否则「真实数据验收」会退化成一句空话。
8. **门禁接线**（Stage 0.4）：`21-poc-05` 步骤跑 `run` 并校验日志出现「§8.5 通过条件」与「Golden 表头对账」两个标题（防空跑），受 `--no-poc` 管辖，全程 `--offline`；`selftest` 作为夹具缺席档同跑。
