# JPA-P4 入口门禁判定与合规偏差

依据 `JPA-09-005《分阶段实现计划》.md` §4.5「P4 入口条件」与 §3「额外强调的六条原则」（尤其原则 1「先闭环再扩展」、原则 2「门禁前置」）；PoC 判据取自 `JPA-09-004《技术验证与 PoC 计划》.md` §8（POC-05）与 §13（POC-10）；判定用语取自 `JPA-09-001` §16.5；上一轮出口状态取自 `JPA-P3-首轮交付物清单.md` §4。

本文件是 **P4 Stage 0 的出口证据**：它逐条回答「P4 的入口条件到底成立没有、不成立的那一条按什么口径处置」，并把三条架构裁定写成文字而不是留在对话里。**本文件不宣布任何版本、不翻转任何产品导航、不改动任何 `crates/*` 代码**——Stage 0 的边界正在于此。

## 0. 一句话结论

**P4 的三条入口条件：一条按偏差处置（M3 未达成）、一条按 CONDITIONAL 满足（POC-05 / POC-10）、一条实测满足（深度分析门禁 21/22 已接入并实跑）。据此 P4 的库能力侧（Stage 1~6 的 crate、解析、分析、可视化数据模型、CLI 出口）可以开工；产品可见性侧（CPU 页导航翻转、`0.5.0 → 1.1.0` bump）冻结至 M3→1.0.0 收口轮。**

## 1. 入口条件逐条判定

`JPA-09-005:315` 原文：

> **入口条件**：M3 达成；POC-05、POC-10 PASS；深度分析门禁中 POC-05/10 部分满足。

| # | 入口条件 | 判定 | 权威证据 |
|---|---|---|---|
| E1 | **M3 达成** | **未达成 → 按偏差 D-P4-01 处置** | `JPA-P3-首轮交付物清单.md` §0 **O2「不判 M3」** + §4.1「0.5.0 结论 = **PASS_WITH_LIMITATIONS**」+ §4「能力面：七个分析/UI WP 未启动，因此 0.5.0 不是用户可见的分析产品」。`Cargo.toml:13` 现为 **`0.5.0`**，**1.0.0 从未宣布**；P3 commit #2 = `8229b95`（本轮 HEAD 已到 `f35bc41`，其后为三轮审计的 docs-only 提交） |
| E2 | **POC-05 PASS** | **CONDITIONAL（退出码 2，门禁视为通过）**，§8.5 六条 5 PASS / 1 CONDITIONAL / **0 FAIL** | `poc/reports/POC-05-实验报告.md` §15；`poc/reports/data/POC-05-console.txt` 的「整体结论：CONDITIONAL」行 + `POC-05-result.json`；门禁步骤 `21-poc-05` / `21b-poc-05-selftest` 的 rc 均为 2 |
| E3 | **POC-10 PASS** | **CONDITIONAL（退出码 2，门禁视为通过）**，§13.5 六条 5 PASS / 1 CONDITIONAL / **0 FAIL**；**渲染可行性专项 PASS 且无需降级** | `poc/reports/POC-10-实验报告.md` §15；`poc/reports/data/POC-10-console.txt`「POC-10 判定：CONDITIONAL」+ `POC-10-result.json` / `POC-10-gate.json` / `POC-10-selftest.txt` / `POC-10-perf-ignored.txt` |
| E4 | **深度分析门禁中 POC-05/10 部分满足** | **达成**：`scripts/quality-gate.sh` 新增 `21-poc-05` / `21b-poc-05-selftest` / `22-poc-10` / `22b-poc-10-selftest` 四步并全部实跑通过 | 见本文件 §4 |

**关于 E2/E3 为什么是 CONDITIONAL 而不是 PASS**：`JPA-09-004` §22.2 的结论分类里 CONDITIONAL 是合法结论，而 POC-05 §8.2 第一臂与 POC-10 §13.2「丢样」维度依赖 **async-profiler 二进制**，本机无该二进制且无网络（`poc/Cargo.toml` 全程 `--offline`）。把合成数据跑出的结论写成 PASS 会让「真实采集器的字段填法」这一未验证面被静默吞掉——这正是 P3 清单 **D-44**（跨 target 能编译 ≠ 目标平台运行时正确，据此**不宣布 R-26 收窄**）确立的先例：**能力边界必须与结论同处，不能只写在「已知限制」小节里**。两条 PoC 的 `limitations` 已同时落在 JSON 与 console 两处，判定表与报告不会说两套话。

## 2. 三条关键裁定（本文件的正题）

### 裁定 §1 —— P4 数据侧与 M3 缺口解耦，产品可见性冻结

**内容**：P4 的 12 个 WP 只依赖 **P3 已 ACCEPTED 的 profile/method 领域模型 + parser 范式 + query/data-access 读取路径**，不依赖被推迟的 GC 分析 / 线程关系 / 死锁 / UI / 报告七个 WP。因此 P4 的**库能力**可与 M3 收口并行推进；但**产品可见性接线冻结至 M3→1.0.0 收口后**。

**依据（不是权宜，是依赖事实）**：

- `crates/domain/src/profile.rs`（2 136 行）已把 `JPA-02-003` §18 的语义硬约束做成**结构级守卫**：`SampleWeight::summable_with` / `is_consistent_with`、`AggregationContext::may_sum_with`、`ProfileMetric::caveat()`、`Frame::identity_is_admissible()` / `is_direct_observation()`、`Stack` 的三个一致性断言、`QualitySummary` / `SamplingLoss`。其模块头 `:15-17` 明写本层不实现 Self/Total 聚合、调用树、火焰图宽度、差分归一化，**全部留给 analysis 层**——P4 的职责边界由 P3 的代码而不是由本计划单方面划定。
- `crates/domain/src/method.rs` 的 `MethodIdentity::is_admissible()` 是 WP-P4-010 的直接入口。
- `crates/parser-core/src/descriptor.rs:18,65` 已登记 `DataFormat::CpuProfile`；`crates/application/src/import_service.rs:889` 已把 `CpuProfile → DatasetType::Profile`。
- `crates/data-access/src/entity_store.rs:751,774,792` 已有 `EntityMapping for ProfileSession / Profile / Sample`；`entity_store/jfr.rs:61,335-347` 已把 `jdk.ExecutionSample → profile::Sample` 落地。

**冻结的确切范围**（Stage 5.2 / Stage 6.5 受此约束）：

| 动作 | 本轮是否执行 | 理由 |
|---|---|---|
| 新建 `parser-profile` / `analysis-cpu` / `analysis-method` / `visualization` 四 crate 及其测试 | **执行** | 库能力，不构成用户可见行为 |
| `crates/app-desktop/src/flame.rs` 的渲染实现 + 离屏测试 | **执行** | 离屏测试不进入产品导航，是渲染正确性的唯一自动化证据 |
| `nav.rs` 加 `View::Cpu` / `IMPLEMENTED` 3→4 / `app.rs` 分发加臂 | **不执行** | 属产品可见性，M3 未收口即翻转会交付一个「七个分析/UI WP 未启动」却带 CPU 页的 1.x，与 §4.1 的 0.5.0 限制声明矛盾 |
| `Cargo.toml:13` `0.5.0 → 1.1.0` | **不执行** | 依原则 1 与原则 6「每阶段可发布」：跳过 1.0.0 跨版会让对外接口沉默跨版；本轮只在 P4 清单 §1.1 写清裁定，不落地 bump |
| `jpa cpu analyze` CLI 子命令 | **执行** | CLI 是本轮交付物的出口面之一，且 `app-cli` 的既有命令本就不属"产品导航可见性"；其输出必须带 `confidence_limit` 与限制声明 |

**这条裁定的失效条件**：M3→1.0.0 一旦收口（七个 WP 交付并判 1.0.0），本冻结自动解除，翻转动作归入那一轮或 P4 清单登记的后续轮。**不得**用「P4 已经做完」反向推定 M3 已达成。

### 裁定 §2 —— PoC 判定诚实性优先于门禁绿灯

**内容**：缺 profiler 二进制时判 CONDITIONAL 并逐条登记限制，**不得写成 PASS**。门禁既有语义（`run_poc`：rc 0=PASS、**rc 2=CONDITIONAL 均算通过**）本就是为这种情况设计的，无需为了让日志出现 `PASS` 而放宽结论。

**执行细节**：`scripts/quality-gate.sh` 的 `run_poc` 同时要求「rc ∈ {0,2}」与「判定表标题在日志中出现」，两个条件缺一不可——后者防的是「不带子命令时只打印用法也以 0 退出」那类空跑（P3 的 `12-poc-07` 踩过的坑）。

**本轮新增的两处自我纠错**（详见 `POC-10-实验报告.md` §10.8，属同一裁定的应用）：

1. §13.3 的 `Differential Flame Graph` 行原本读 `sources[0]`（GD-P12）的判定表，而差分判定登记在 GD-P13 表里，于是打印成「期望表 **0** 条判定全部命中」——**「0 条全部命中」是永真式，正是探针串要防的空跑**。已改为逐份累加，主轮 / 门禁轮 / selftest 三档现在都是「2 条判定全部命中」。
2. `decoupling_verdict` 在小轮帧时低于 0.5 ms 计时分辨率时会把增长比值抹平成 `1.00×` 打印，实测 0.09→0.21 ms 被显示成「增长 1.00×」。已改为**比值照实打印 + 显式标注该比值不作判据、改判绝对上界 16.7 ms**。判定逻辑与三档结论均未改变，改的是可证伪性。

### 裁定 §3 —— 本轮不建 `analysis-core`

**内容**：P4 不引入 `analysis-core` 抽象层。分析层第一个 crate（`analysis-cpu`）就确立范式：**纯函数 + 显式 merge 幺半 + 由 `application` 层用 `task::CpuPool` 并行**；跨 analysis crate 的共享一律走 `domain` 类型，不走基类。

**理由**：`JPA-09-003` §4.6.1 的共享契约要等 P5 出现**第二个** analysis 消费者时才成型。当前 `analysis-cpu` 与 `analysis-method` 共享的是 `domain::profile::*` / `domain::method::*` 这些**已有**类型，不是分析实现；先抽基类是把两个尚未稳定的实现强行对齐，属投机抽象。

**POC-10 给出的实证支持**：本 PoC 里唯一被两个消费者（`aggregate.rs` 的 `merge` 与 `report.rs` 的守卫对账）共享的东西是 `guard_reason()` 一个纯函数——`tests/semantics.rs::guards_have_a_single_implementation` 直接断言 `guard_reason(&s) == absorb(&s).err()`，用**测试**证明判据没有第二处实现，而不是用**基类**证明。这条测试的形态就是 P4 产品侧该做的事。

**连带禁边**：`analysis-method` 绝不 `use jpa_analysis_cpu::`（`JPA-09-003` §5.3 禁 Analysis A→B 私有实现）。差分 verdict 因此落 `domain`（Stage 5.0），不落任一 analysis crate——`POC-10` 的 `diff.rs` 实测证明同一个 `ComparabilityVerdict` 同时被差分树与归一化策略消费，放哪一侧都会成禁边。

## 3. 偏差登记

编号沿用 P3 清单 §5 的 `D-nn` 序列（P3 已到 **D-53**），本文件是 P4 偏差的**首立处**，最终由 `docs/reports/JPA-P4-首轮交付物清单.md` §5 汇总接续。

| ID | 偏差 | 影响 | 处置 | 关闭条件 |
|---|---|---|---|---|
| **D-P4-01** | **M3 未达成即进入 P4**：1.0.0 从未宣布，WP-P3-008/010~015 标「属下一轮」，`version` 停在 `0.5.0` | 违反 `JPA-09-005` §4.5 入口条件第 1 项与 §3 原则 1 | 按**裁定 §1** 解耦：只推进库能力，产品可见性冻结；本文件即书面处置 | M3 收口并宣布 1.0.0 的那一轮（P4 清单 §1.1 记版本口径） |
| **D-P4-02** | **POC-05 判 CONDITIONAL 非 PASS**：§8.2 第一臂（async-profiler 真实产物）NOT_RUN；§8.3 有 4 个面属「collapsed 格式根本表达不了」（Sample Type / Sampling Interval / 会话信息 / 真实内联 marker），已用 `FacetStatus::NotExpressible` 显式出状态 | 真实采集器字段填法未验证；§8.4 语义判定 basis 只到 **Inferred** 未到 **Declared** | 判定表 + JSON + console 三处同源披露；`21-poc-05` / `21b` 按 rc=2 通过；WP-P4-001 只交付**文件形态适配**，在线 `ProfilerAdapter` 标属 P7 `collector-profiler`（`JPA-03-006` §4.4） | 取得 async-profiler 二进制（或等价采集器）后复跑 POC-05 第一臂 |
| **D-P4-03** | **POC-10 判 CONDITIONAL 非 PASS**：§13.2 九类中「丢样」只能内联构造（collapsed 无处承载 `lost_count` / `loss_ratio`） | 采集器自报的丢样信息未经真实产物验证 | `22-poc-10` / `22b` 按 rc=2 通过；**渲染可行性专项本身是 PASS 且无需降级**，WP-P4-008 形态就此定案 | 同 D-P4-02 |
| **D-P4-04** | **`DataFormat::CpuProfile` 已登记 `html` 扩展名，但本轮 `parser-profile` 只认领 collapsed（+ 可选 stack 多行）** | 与 `descriptor.rs:65` 的现登记冲突，若 `ParserDescriptor` 仍声明 html 支持即违反 `JPA-09-003` §4.3「能力属实」 | Stage 2.1 在 `ParserDescriptor` 里**显式声明 html 未支持**，并在本表接续登记；不改 `descriptor.rs` 的格式枚举（那是 P3 已验收的登记表） | Stage 2 落地时；若届时决定支持 html 则撤销本行并补 PoC 面 |
| **D-P4-05** | **POC 内存结论不可直接搬到产品侧**：本 PoC 非流式，实测 10 万样本吃 980 MB 而聚合输出只有 2 001 个键；节点表示 1 146 B/节点 | 若产品侧照搬，「内存随键基数增长」这条会成假结论 | 升格为 Stage 3 **硬约束**：`analysis-cpu` 必须边收 `BatchWriter` 批次边 `absorb`；验收判据用 `kernel::procres::CountingGlobalAllocator::peak_bytes()` 随键基数而非样本数增长；节点紧凑化列为 WP-P4-007 设计前置 | `crates/analysis-cpu/tests/resource_budget.rs` 出实测数 |
| **D-P4-06** | **本轮无 Linux / Windows / JDK 11/17/25 任何新增覆盖**，且 CPU Profile 夹具全部是 macOS arm64 上人工构造（`INDEX.csv` 的 `synthetic` 标记 + `origin=self-generated`） | P4 的运行时结论继承 P3 的 D-44 / R-40，且**新增一层**：连 collapsed 的真实产出环境都只有一个 | 夹具与结论一律标环境；兼容性一律记「环境受限未完成」，不写成通过 | 环境项，非编码项（同 P3 §4.2 第 4 条口径） |

## 4. 深度分析门禁接入（E4 的证据）

`scripts/quality-gate.sh` 新增四步，沿用 16~19 的防空跑逻辑（**退出码 0/2 都算通过 + 日志必须出现判定表标题**），受 `--no-poc` 管辖，全程 `--offline`：

| 步骤 | crate | 子命令 | 探针串（`grep -qF`） | 实测 rc | 实测日志 |
|---|---|---|---|---|---|
| `21-poc-05` | `poc-05-profile` | `run --json … --console …` | `§8.5 通过条件` | **2** | 命中（1 处） |
| `21b-poc-05-selftest` | `poc-05-profile` | `selftest` | `§8.5 通过条件` | **2** | 命中 |
| `22-poc-10` | `poc-10-flame` | `run --quick --frames 6 --json poc/reports/data/POC-10-gate.json --console …` | `── 通过条件 ──` | **2** | 命中 |
| `22b-poc-10-selftest` | `poc-10-flame` | `selftest` | `── 通过条件 ──` | **2** | 命中 |

设计取舍：

- **`--quick` 而非全量**：把渲染规模档过滤到 ≤10k 节点、每档 4 帧。1M 压测属性能轮（`13-baseline` / `scripts/baseline.sh` 的口径），塞进门禁轮要多十几秒并常驻 1 GB，与 P3 **D-49 / R-37** 的机器预算（本机数据卷可用 ~9 GiB）冲突。`--quick` 仍跑完整判定表与 golden 对账，只是不跑 100k/1M 两档与滚动/真实聚合两个专项（`report.rs:715` 的 `if !quick` 分支），**六条门禁判定与全量档完全一致**（已逐行 diff 两份 console 核实，差异只在被有意跳过的规模行）。
- **两个 `selftest` 档的存在理由**：夹具全部缺席时也必须能证明「表解析 + 守卫链路」自洽。只有 `run` 一档的话，门禁绿可能只是"读到了夹具"而不是"逻辑对"。
- `--no-poc` 分支同步登记 `21/21b/22/22b-poc-run=SKIPPED(--no-poc)`，跳过有据可查而不是静默。
- 脚本已 `bash -n` 校验通过。

**权威门禁轮尚未执行**：本文件的数字来自逐条手工等价命令（`cargo run --release --offline --manifest-path poc/Cargo.toml -p …`），**不代替** Stage 6.4 的 `scripts/quality-gate.sh --offline --fuzz` 唯一权威轮。按 P3 清单 §9.2 / PD-6 冻结规则，易变数（用例计数、门禁步数）的唯一权威是 P4 清单 §1，本文件只引用「§4 表 + 证据路径」。

## 5. Stage 0 交付物清点与出口门判定

### 5.1 交付物

| 计划条目 | 交付物 | 状态 |
|---|---|---|
| **0.1** Profile Golden 数据集 | `tests/fixtures/scripts/gen-synthetic-profile.py`；`tests/fixtures/profile/GD-P12-jdk21-macos-aarch64-cpu/`（860 B / 17 条栈 / 权重 385 / 深度 50）与 `GD-P13-jdk21-macos-aarch64-wall/`（152 B / 7 条栈 / 2 350 ms），各带全字段 `meta.yaml`；`tests/fixtures/INDEX.csv` 的 GD-P12/GD-P13 由 `PLANNED` 改 **`VERIFIED / COLLECTED`**（含 size / sha256 / `expected_summary` 三列）；期望表 `tests/golden/profile/GD-P12.yaml`（75 帧 + 深链）/ `GD-P13.yaml`（11 帧 + 2 条差分判定） | **达成**：`bash tests/fixtures/scripts/verify.sh --index` → **断言 176 条全过 / rc 0**；全量 `verify.sh` → **断言 350 条 / rc 0**。度量名与 `verify.sh::compute_metrics` 词表一致（避开 P3 **D-36** 的长短名不匹配坑） |
| **0.2** POC-05（`poc/poc-05-profile`） | 7 个源文件 5 098 行 + `fixtures/handcrafted/` 5 份变体；三臂输入（JFR `GD-S02` 真实 10 371 条 `jdk.ExecutionSample` / 合成 collapsed / 手工含 inline-native-截断变体）；§8.3 十二面逐项出状态并区分 `NotExpressible`；§8.4 五类语义给**不依赖字段名**的判据 | **CONDITIONAL**；`cargo test -p poc-05-profile` **51 passed / 1 ignored**；fmt 与 `clippy --all-targets -D warnings` clean；报告 + 2 份原始件已归档 |
| **0.3** POC-10（`poc/poc-10-flame`） | 9 个源文件 + 3 个集成测试文件共 **4 975 行**；§13.3 九项算法齐备（`normalize / aggregate / flame / diff`）+ §13.4 五条约束各有被执行过的负例 + **egui 离屏渲染专项**（1k/10k/100k/1M 四档 + 滚动 + 真实聚合） | **CONDITIONAL**；`cargo test -p poc-10-flame` **35 lib + 8 golden + 6 semantics = 49 passed / 4 ignored**；fmt 与 clippy clean；报告 + 6 份原始件已归档。**渲染结论：PASS 且无需降级** |
| **0.4** 门禁接入 + 合规登记 | `scripts/quality-gate.sh` 四步（§4）；本文件（§2 三条裁定 + §3 偏差） | **达成** |

### 5.2 出口门

> Stage 0 出口门（计划原文）：POC-05/10 报告已归档（PASS 或 PASS_WITH_LIMITATIONS，限制已披露）+ 三条裁定已写入 P4 清单 → 方可进入 Stage 1。

- **POC-05 / POC-10 报告已归档**：✅ `poc/reports/POC-05-实验报告.md`、`poc/reports/POC-10-实验报告.md`（各按 `JPA-09-004` §22.1 十六段结构 + §22.3 证据要求），限制在报告 §12 与判定表、JSON 三处同源。
- **三条裁定已书面化**：✅ 本文件 §2。其中「写入 P4 清单 §0 已裁定口径」的落盘动作随 Stage 6.4 新建 `JPA-P4-首轮交付物清单.md` 时接续（本文件是裁定的**首立处**，清单是**汇总处**，两处内容必须一致，以本文件 §2 为准）。
- **入口条件不成立项已处置**：✅ E1 → D-P4-01（解耦 + 冻结）。

**判定：Stage 0 出口门成立，可进入 Stage 1。** 附带条件：Stage 5.2 的导航翻转与 Stage 6.5 的版本 bump 受裁定 §1 冻结，执行前必须先确认 M3 是否已在别处收口；未收口则只交库能力与离屏测试。

## 6. 可复算命令（本文件所有判定的复跑方式）

```bash
# E4 门禁四步的等价手工命令（退出码 2 = CONDITIONAL = 通过）
cargo run --release --offline --manifest-path poc/Cargo.toml -p poc-05-profile -- run \
  --json poc/reports/data/POC-05-result.json --console poc/reports/data/POC-05-console.txt
cargo run --release --offline --manifest-path poc/Cargo.toml -p poc-05-profile -- selftest
cargo run --release --offline --manifest-path poc/Cargo.toml -p poc-10-flame -- run \
  --quick --frames 6 --json poc/reports/data/POC-10-gate.json \
  --console poc/reports/data/POC-10-gate-console.txt
cargo run --release --offline --manifest-path poc/Cargo.toml -p poc-10-flame -- selftest
# 探针串自检（防空跑）：两条都必须输出 ≥1
grep -c "§8.5 通过条件" poc/reports/data/POC-05-console.txt
grep -c -- "── 通过条件 ──" poc/reports/data/POC-10-gate-console.txt

# 0.1 数据集自校验（本文件写 176 / 350 两条）
bash tests/fixtures/scripts/verify.sh --index | grep 断言   # → 全部通过（断言 176 条）
bash tests/fixtures/scripts/verify.sh     | grep 断言   # → 全部通过（断言 350 条）

# 两份 PoC 的代码质量
cargo test  --offline --manifest-path poc/Cargo.toml -p poc-05-profile -p poc-10-flame
cargo clippy --offline --manifest-path poc/Cargo.toml -p poc-05-profile -p poc-10-flame --all-targets -- -D warnings

# 渲染/资源专项（默认 #[ignore]，本文件 §9/§11 数字的出处）
cargo test --release --offline --manifest-path poc/Cargo.toml -p poc-10-flame -- --ignored --nocapture
```
