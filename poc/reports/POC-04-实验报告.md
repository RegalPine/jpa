# POC-04 实验报告：HPROF 文件解析验证

> 依据 `JPA-09-004《技术验证与 PoC 计划》.md` §7 执行，报告结构遵循 §22.1，结论分类遵循 §22.2，证据要求对应 §22.3。
> 语义口径引 `JPA-03-007` §3.2~§3.6（HPROF 记录结构）、§7.4（畸形件清单）；快照边界引 `JPA-04-004` §3（HPROF 是 dump 时刻的静态快照）。判定用语引 `JPA-09-001` §16.5。
> 本报告所有数字均为本机真实运行结果，与 `poc/reports/data/POC-04-result.json` 同源（console 与 JSON 由同一次 `run()` 产出，不存在两套说法）。
>
> 复跑命令（产物写回 `poc/reports/data/`，路径不含用户主目录）：
>
> ```bash
> # 主轮：§7.2 十一面 + §7.4 十实验 + §7.5 六条件 + §7.6 四禁令 + §7.3 四维
> cargo run --release --offline --manifest-path poc/Cargo.toml -p poc-04-hprof -- run \
>   --console poc/reports/data/POC-04-console.txt --json poc/reports/data/POC-04-result.json
> # 规模档：追加 H2/H3/H4（需要本机已跑过 tests/fixtures/scripts/collect-hprof.sh --scale）
> cargo run --release --offline --manifest-path poc/Cargo.toml -p poc-04-hprof -- run --scale \
>   --console poc/reports/data/POC-04-console-scale.txt --json poc/reports/data/POC-04-census-scale.json
> # 门禁档：不读外部夹具也必须证明表解析与守卫链路自洽（防空跑）
> cargo run --release --offline --manifest-path poc/Cargo.toml -p poc-04-hprof -- selftest \
>   --console poc/reports/data/POC-04-selftest.txt --json poc/reports/data/POC-04-selftest.json
> ```
>
> 本轮的实质进展不是「HPROF 解析器写完了」，而是**四条从上一轮带过来的自我信任被实测推翻**：
> 「真实 32 位 HPROF 拿得到」是假的（§12 第 1 条，64 位 JDK 即使开压缩 oop 也写 8 字节 identifier，`identifier_size` 两臂同为 8）；
> 「census 的边数与建图的边数是同一个数」是假的（§10 第 3 条，raw = resolved + dangling，GD-P10 上差 595 条）；
> 「`jcmd GC.class_histogram` 可以和 dump 逐数字对账」是假的（§10 第 4 条，它取的是 dump 之后的另一时刻）；
> 以及一处**证据自证**缺陷：JSON 里的 `synth_file` 同源守卫原本被硬编码文件名白名单架空（§10 第 5 条），修完之后伪造臂才真的会被拒。

## 1. 基本信息

| 项目 | 内容 |
|---|---|
| PoC ID | POC-04 |
| 实验名称 | HPROF 文件解析可行性验证（Header / Identifier Size / Record / Class Dump / Instance Dump / Object Array / Primitive Array / GC Root / Heap Dump Segment / Constant Pool / Class Loader 十一面 + 十项关键实验 + 六条通过条件 + 四条快照禁令） |
| 规范依据 | JPA-09-004 §7（§7.1 目标 / §7.2 十一面 / §7.3 H0~H4 数据集 / §7.4 十实验 / §7.5 六条件 / §7.6 特别约束）；数据结构 JPA-03-007 §3.2~§3.6 与 §7.4 |
| 执行版本 | git HEAD `0a5cede` + 未提交工作区改动（`poc/poc-04-hprof` 为本轮新建，Stage 0 收口时单独 commit，见 §12 第 7 条） |
| 执行时间 | 2026-12-02（本机 UTC 收口，见 `POC-04-result.json`） |
| 工程位置 | `poc/poc-04-hprof/`：**8 个源文件 3 512 行**（`census 1 082 / lib 668 / hprof 536 / experiments 491 / facets 258 / conditions 224 / golden 161 / main 92`） |
| 测试规模 | 主轮 `run`：**FACETS_TOTAL=11 / NOT_PASS=0 / FAIL=0 / NOT_MEASURED=0**，E1~E10 全 PASS，C1~C6 全 PASS，P1~P4 全 REFUSED（退出码 0）；`run --scale` 7 臂同上全绿（退出码 0）；`selftest` 内存构造件 15 项度量逐行 OK；`cargo fmt --check` 与 `cargo clippy --all-targets -- -D warnings` **均 clean** |
| 依赖纪律 | crate 内自含实现，**零 path 依赖产品 crate**（`crates/*`），零新增外部 crate（`Cargo.toml` 依赖段为空，只用 `std`）；全程 `--offline` |
| 数据来源 | Stage 0.1 交付的 `tests/fixtures/hprof/`：合成件 `synthetic/synthetic-h0-id{4,8}.hprof` + 10 份 `synthetic/malformed-*.hprof` + 真实件 `GD-P10-jdk21-macos-aarch64-small/raw/heap-jdk{21,8}-{all,default}.hprof` + `GD-P11-...-medium/` + `POC-04-scale-h{2,3,4}/` |
| 负责人 | 数据基础设施方向（P5 入口门禁） |
| 结论 | **PASS_WITH_LIMITATIONS**（退出码 0，门禁直接通过）。§7.5 六条通过条件 **6 PASS / 0 FAIL**；§7.2 十一面 **11 PASS**；§7.4 十实验 **10 PASS**；§7.6 四条禁令 **4 REFUSED**（REFUSED 即符合）。限制全部来自**环境不可得**（无 Heap Analyzer 商业级 oracle、无 32 位 JDK）与**口径边界**（活体臂时点、大档可达性），逐条见 §12 |

## 2. 技术假设

对应 §7.1「Rust 能否解析真实 HPROF 文件，为对象图、引用链和支配树提供可靠输入」，逐条给验证方式与实测结果：

| 编号 | 技术假设 | 验证方式 | 结果 |
|---|---|---|---|
| B1 | 只用 `std` 就能完整读出 HPROF 的 11 个解析面（不需要第三方 hprof crate） | §7.2 逐面出判定行，每面带**可复算证据串**而非「已实现」 | **成立**：11/11 PASS；GD-P10/jdk21-all 上 `UTF8=42 701 / LOAD_CLASS=1 016 / CLASS_DUMP=1 014 / INSTANCE_DUMP=44 365 / OBJ_ARRAY=4 470 / PRIM_ARRAY=22 188 / root=989 条（去重 931 个对象）`，与 `hprof-census.py` 独立臂逐项一致（§8） |
| B2 | `identifier_size` 从 Header 读一次即全局生效，不需要按记录猜 | 合成件同图双宽（id8 / id4），比逻辑量与字节量 | **成立**：`objects=168 / edges=198 / reachable=124` 两臂完全相等，`shallow` 由 3 156 B 缩到 2 112 B（§8 E1）——**逻辑量与宽度无关、字节量随宽度缩放**，这正是宽度必须显式建模的判据 |
| B3 | 未知记录可以「跳过并计数」而不是中断 | 合成 `malformed-unknown-record.hprof` / `malformed-unknown-subrecord.hprof` | **成立**：顶层未知记录进 `unknown records` 直方图（真实臂为 `{}`，即真实 dump 全部识别），段内未知子记录有独立计数器；未知 ≠ 失败，未知也 ≠ 静默 |
| B4 | 不完整 / 截断记录可以被显式报告，且前缀结果仍可交付 | `malformed-incomplete-record.hprof`、`malformed-truncated.hprof` | **成立（且这是本轮改造重点）**：E3「不完整记录 1 条；**前缀仍交付 29 个对象**，未静默返回 0；degraded=1，notes 1 条」；E9「判为不完整的记录 1 条；已解析对象 168 / 记录 87」——判据是「Partial Result + 留痕」，不是 `Ok` 掩盖 |
| B5 | 超大 array 声明不会导致按声明预分配 | `malformed-huge-array.hprof` + 声明长度先与段内剩余字节对账 | **成立**：E4 `peak payload buffer=4 430 B`（预算 `4 MiB`），`halt=None`；声明元素数与段内剩余不一致时按剩余截断并记 note，**不按声明分配**（§11） |
| B6 | 重复 object id 可去重且不丢计数 | `malformed-duplicate-records.hprof` | **成立且口径必须区分**：E5「重复 object id 139 次；**dump 计数 307 vs 去重 id 168**」——边表按 id 合并，计数保留两条 dump 并**显式报重复**。只有「去重后一个数」的实现无法区分「本来就没有」和「塌缩掉了」 |
| B7 | 循环引用不会让可达性计算死循环 | `synthetic-h0-*` 内置 5 节点环 + DFS 三色 | **成立**：E6「回边（DFS 三色判环）5 条；可达对象 124；可达性计算在环上终止」——环由三色标记而非深度上限兜住，**没有任何人为递归截断** |
| B8 | GC Root 可以按类型分类且「根记录数」与「根对象数」必须分开 | 15 类根全计数 + 合成件多根 | **成立（并纠正了一个直觉错误）**：E7「**27 条 root 记录 / 15 种类型 / 去重后 24 个根对象**（多条记录指向同一对象是常态，不能按记录数当根数）」；真实臂 989 条记录去重为 931 个对象；`roots_by_type` 逐类对账 15/15 相等（C3），`id=0` 的无效根单独计数（0 条） |
| B9 | 类信息缺失的对象可以「计入总数但标 undetermined」 | `malformed-no-class-dump.hprof` / `malformed-missing-utf8.hprof` | **成立**：E8「无 CLASS_DUMP 的类 17 个；受影响实例**仍计入对象总数 139**（不静默丢弃）；这些实例的字段边按 undetermined 处理，**不当零引用**」。这是 POC-09 的 P-5（不静默丢弃）得以成立的前提 |
| B10 | 解析可以从字节 checkpoint 续跑且结果与一次性扫描一致 | 在第 86 条记录处中断后续跑 | **成立（强于预期）**：E10「checkpoint@5 470 B；中断点已解析 29 个对象（前缀可交付）；**续跑 56 项度量与一次性扫描逐数字相等**；差异 `[]`」。断点续跑不是「大致相同」而是**度量级全等**，因此 Stage 3 的流式落库可放心分片 |
| B11 | 解析过程天然带内存预算与进度 | `max_payload` 硬上限 + 每 4 096 条顶层记录采样 | **成立**：C6「进度：每 4 096 条记录采一次 (bytes,records,objects)，真实臂样本数 `[10, 2, 10]`；驻留估计 `[8 717 880, 3 550 768, 36 654 040]`」；上限超限走 `Budget` 错误（`census.rs:374-380`），默认预算 `1 << 30` |
| B12 | HPROF 里含有足够信息推断历史分配次数 / 生命周期 / 泄漏 / 分配栈 | 四条负例逐条出口 | **不成立，且这是本 PoC 必须写进产品契约的部分**：P1~P4 全部 `REFUSED` 并各给替代出口（分配次数→JFR `jdk.ObjectAllocationInNewTLAB`；生命周期→GC 日志/JFR；泄漏→只产 `LeakCandidate`（候选+证据链+置信度+**反证条件**）；分配栈→JFR 或 profiler，且两者栈不得混为同一语义）。文案级禁令已写成测试断言（§8 末段） |
| B13 | 两遍扫描（census 与建图）的对象数/边数天然相同 | 交叉守卫：JSON 里带 `metrics` + `synth_file`，与本次 `--file` 同源才参与对账 | **成立但口径必须统一到 raw**：主轮 7 臂两臂交集 **330 项、差异 0 项**（`run` 档 168 项、0 差异）；但边数一开始拿 resolved（135 682）比 census raw（136 277）直接 FAIL，差 595 条悬空——见 §10 第 3 条与 POC-09 §12 |
| B14 | `jcmd GC.class_histogram` 可以作为逐数字对账的厂商级 oracle | 与 census 的 top-15 直方图同列比对 | **不成立（口径限制，非解析缺陷）**：histogram 取的是 **dump 之后的另一时刻**，实测 `[I 1 134 / 4 046 024 B` vs census `[I 2 943 / 6 942 264 B`、`[B 9 234` vs `19 209`、`String 9 148` vs `11 107`（§10 第 4 条）。活体臂只能用于**类名与存在性复核**，不能用于逐数字对账 |

## 3. 实验目标

1. **解析完备性（§7.2）**：11 个解析面各自给出**被执行过的判定行 + 可复算证据串**，不接受「代码里有这个分支」。证据串必须带真实计数（如 `Instance Dump | PASS | 44 365 个；布局未知类 0 个；实例字段边 58 344`）。
2. **鲁棒性（§7.4）**：十项关键实验覆盖 identifier 宽度、记录类型、不完整、超大 array、重复、环、多根、类信息缺失、截断、中断恢复——每项都必须**实际喂入一份夹具**并落数字。畸形件由 Stage 0.1 的 `gen-synthetic-hprof.py` 按 JPA-03-007 §7.4 生成，本 PoC 不自造期望常数。
3. **预算与进度（§7.5 第 4、6 条）**：payload 缓冲按记录复用、声明长度先与段内剩余对账；预算超限是**拒绝**而不是继续吃内存。16 GiB 整机上千万级对象是本轮实测下限而不是上限。
4. **快照边界（§7.6）**：四条推断禁令必须**在判定表里以 REFUSED 出现**，并给出「能给什么 / 要它得走哪个数据源」的替代出口，供 Stage 3~5 的产品文案与 `analysis-memory` 出口类型直接引用。

**不作为本 PoC 目标**：对象图/支配树/Retained Size（POC-09，Stage 4~5）；产品 crate `parser-hprof` 的任何改动（Stage 0 纪律：PoC 与产品代码**共享数据、不共享代码**，`poc/poc-11-analysis/Cargo.toml:11` 先例）；HPROF 的分配追踪扩展记录语义（`STACK_FRAME`/`STACK_TRACE` 本 PoC 只计数，见 §12 第 5 条）；把 HPROF 大文件塞进 git（裁定 §3）。

## 4. 实验环境

| 项目 | 实测值 | 采集方式 |
|---|---|---|
| 主机 | Apple M1（arm64）/ 8 逻辑核 / 16 GB / macOS 26.7.3 | `uname -m`、`sw_vers -productVersion` |
| Rust | rustc 1.99.1（`poc/rust-toolchain.toml` 固定）；全部 `--release --offline` | `rustc --version` |
| JDK（臂②） | Temurin **21.0.13.1** arm64（`openjdk version "21.0.13.1" 2026-11-17 LTS`） | `java -version` |
| JDK（臂③） | Oracle **1.8.0_202** x86_64（`Java(TM) SE Runtime Environment (build 1.8.0_202-b08)`） | 该 JDK 自带 `java -version` |
| 采集工具 | `jcmd <pid> GC.heap_dump [-all] <file>`、`jcmd <pid> GC.class_histogram -all` | `tests/fixtures/scripts/collect-hprof.sh` |
| 独立 census 臂 | python **3.14.3**（`tests/fixtures/scripts/hprof-census.py`，1 112 行，跨语言独立实现） | `--metrics` 子命令 |
| 外部依赖 | **零**（crate 只用 `std`；无 serde/无 mmap/无 rayon） | `poc/poc-04-hprof/Cargo.toml` |
| 内存预算口径 | 默认 `max_payload = 1 GiB`（`census.rs:48`）；E4 实验档收紧为 `4 MiB`（`experiments.rs:218`）以证明「按声明预分配」不会发生 | 代码位置随证据串给出 |
| 进度采样 | 每 4 096 条顶层记录采一次 `(bytes, records, objects)`（`census.rs:398`） | 同上 |
| 磁盘 | 本轮新增代码 3 512 行文本 + 6 份证据 < 90 KB；夹具侧大 dump 不入库（裁定 §3） | `wc -l`、`git ls-files` |
| 离线约束 | 全程无网；`--offline` 解析成功 | 门禁日志 `06/07/08` |

## 5. 实验数据

| 数据集 | 来源 | 规模（对象 / 边 / 文件 / Root） | 用途 | 入库状态 |
|---|---|---|---|---|
| `synthetic/synthetic-h0-id8.hprof` | Stage 0.1 `gen-synthetic-hprof.py` 按 JPA-03-007 §3.2~§3.6 直写字节 | 168 / 198 / 12 014 B / 27 条（去重 24） | **真值内生臂**：E1/E5/E6/E7/E9/E10 与 C1~C3 的唯一裁判 | **入库**（`git ls-files` 复算） |
| `synthetic/synthetic-h0-id4.hprof` | 同上，`identifier_size=4` | 168 / 198 / 同图缩宽 | **32 位宽度臂**：唯一真实可得的路径（见 §12 第 1 条） | **入库** |
| `synthetic/malformed-*.hprof`（10 份） | 同上，按 JPA-03-007 §7.4 | 每份针对单一缺陷：incomplete-record / truncated / huge-array / duplicate-records / no-class-dump / missing-utf8 / unknown-record / unknown-subrecord / null-root / identifier-size | E3/E4/E5/E8/E9 的负例输入 | **入库**（10 件全部为 KB 级） |
| `GD-P10-jdk21-macos-aarch64-small/raw/heap-jdk21-all.hprof` | 真机 `jcmd GC.heap_dump -all`（MemoryWorkload，JDK 21） | 72 037 / 136 277（raw）/ 17 646 243 B / 989 条（去重 931） | **臂②真实件**：11 面 + 两遍扫描对账 + 活体臂复核 | **入库**（受控例外，sha256 `4f68f134…0850` 与 INDEX.csv 实测一致） |
| `GD-P10/…/heap-jdk8-all.hprof` | 真机 dump（同 workload，JDK 1.8.0_202 x86_64） | 38 090 / 72 968 / 12 285 547 B / 523 | **臂③跨 JDK**：验 root 类型集合与记录布局差异（`idsize` 仍为 8） | 磁盘在、**不入库**（记 sha256） |
| `GD-P11-jdk21-macos-aarch64-medium/` | 真机 dump（medium：数十万对象，多种对象图结构） | 534 635 / 852 709 / 57 636 805 B / 989 | §7.3 H1 档；结构多样性复核 | 不入库（裁定 §3） |
| `POC-04-scale-h{2,3,4}/` | `collect-hprof.sh --scale`（`-Xmx` 逐档抬高） | H2 980 639 / 2 395 081 / 123 047 296 B；H3 11 094 134 / 19 518 981 / 674 058 566 B；H4 41 581 506 / 74 106 218 / 2 320 302 372 B | §7.3 H2~H4 档（**H3 千万级达成、H4 达 4 158 万**） | 不入库 |
| `tests/golden/memory/synthetic-h0-id{4,8}.expected.yaml` | Stage 0.1 `gen-hprof-golden.py`（各 2 298 行） | 对象/边/Root 分类/top-N 直方图/逐节点 Shallow/Retained/idom/引用路径 | **唯一裁判**（POC-09 用；本 PoC 只产 census 侧数字） | **入库**（13 件） |
| `tests/fixtures/hprof/facts.tsv` | `collect-hprof.sh` 落盘 | 11 行，全 `COLLECTED` | 四维数字的第二份独立记录（与 census 一致） | **入库** |
| `probe-histogram-{all,cds,pair}/` | `jcmd GC.class_histogram` 活体臂 | 3 组、共 28 份原始件 | B14 的否证证据 | **入库** |

入库状态一律以 `git ls-files` 复算为准（P4 **PD-14** 教训）：`tests/fixtures/hprof` 下 **131 件**受版本管理，其中 **`.hprof` 13 个**（10 畸形件 + id4 + id8 + GD-P10 `heap-jdk21-all.hprof`），其余为 meta/原始探针/脚本日志。

## 6. 实验方法

1. **双 Rust 臂 + 跨语言臂三向对账**：
   - 臂 A（建图）：`poc-09-objectgraph` 的 HPROF 读取路径（同一份 §7.2 面的另一实现形态）。
   - 臂 B（census）：`poc-04-hprof::census` 的两遍流式扫描（本 PoC）。
   - 臂 C（跨语言）：`tests/fixtures/scripts/hprof-census.py --metrics`，独立于 Rust 的第二份对象/边/Root 计数。
   对账单位是 56 项度量（`metrics` 字典），交集 168 项（主轮）/ 330 项（含 scale 的 7 臂），**要求差异为 0**。守卫要求 `synth_file` 与被解析文件**同源**（`Path::file_name()` 相等）才参与对账——见 §10 第 5 条。
2. **真值内生**：合成件在生成时即已知对象图（链 10 / 树 40 / 多父 / 5 节点环 / 大数组 / 不可达 44 / 多根 27 条），`hprof_object_count` 等 15+ 项度量由生成器声明、由 PoC 解析回填、逐行 `OK` 才算过（`selftest` 走纯内存构造，不读夹具，证明即使夹具全缺席解析与守卫也不空跑）。
3. **负例优先**：§7.4 的 E3/E4/E5/E8/E9/E10 与 §7.6 的 P1~P4 都是**负例**——判定 PASS 的条件是「缺陷被报出来 / 越界推断被拒」，不是「跑通了」。
4. **宽度双臂**：同一逻辑图写两遍（`identifier_size` = 8 / 4），断言「逻辑量相等 ∧ 字节量随宽度缩放」，从而把「宽度是数据不是常量」钉进回归。
5. **规模递增**：H0 → H1 → H2 → H3 → H4 逐档实测对象/边/记录/文件大小/峰值缓冲/用时六元组，**不接受只用文件大小代替复杂度**（§7.3 原文要求）。
6. **活体复核**：`jcmd GC.class_histogram` 与 census top-15 同列对比类名集合与量级，逐数字差异**只记录不判负**，并在 §10 说明时点口径。

## 7. 实验参数

| 参数 | 值 | 出处与理由 |
|---|---|---|
| `--root` | `.`（仓库根） | `main.rs`；census 自己拼 `tests/fixtures/hprof/…`，传子目录会造成路径重复（本轮踩过，已写进 usage） |
| `--scale` | 主轮关闭 / scale 轮开启 | H2~H4 单份 0.1~2.3 GB，门禁默认轮不该被它拖住；门禁步骤 23 用**主轮**，scale 轮作为报告证据（§9） |
| `--top` | 15 | 类直方图 top-N；15 足够覆盖 workload 的 8 个业务类 + 7 个 JDK 高频类 |
| `max_payload`（默认） | `1 << 30` = 1 GiB | `census.rs:48`，§7.5 第 4 条的硬上限 |
| `max_payload`（E4） | `4 << 20` = 4 MiB | `experiments.rs:218`，故意收紧以证明超大 array 不会按声明预分配 |
| 进度采样间隔 | 4 096 条顶层记录 | `census.rs:398`；真实臂样本数 `[10, 2, 10]`（scale 档 `[10, 2, 10, 10, 10, 11]`） |
| 中断点（E10） | 第 86 条记录（共 88） | 故意落在最后一段中段，才能同时验「前缀可交付」与「续跑全等」 |
| 环长（E6/B7） | 5 节点 | 合成件构造，同时是 POC-09 SH-2 的断言对象 |
| 宽度臂 | `identifier_size` 8 / 4 | 合成件；真实件两 JDK 均为 8（§12 第 1 条） |
| 退出码 | 0 = 全通过；2 = 有 NOT_RUN/NOT_MEASURED；1 = 真失败 | `main.rs` 末段（沿用 P4 的 21/22 先例），门禁只接受 0 与 2 |

## 8. 实验结果

### 8.1 §7.2 十一面（真实臂 GD-P10/jdk21-all 的证据串）

```
HPROF Header        | PASS | JAVA PROFILE 1.0.2 / idsize=8 / ts=1796204905
Identifier Size     | PASS | 全部 id 按 8 B 读取，UTF8=42701 LOAD_CLASS=1016
Record              | PASS | 共 43790 条；未知 {}；不完整 0
Class Dump          | PASS | 1014 个；含字段表类 433 个；super 链 1013 条
Instance Dump       | PASS | 44365 个；布局未知类 0 个；实例字段边 58344
Object Array        | PASS | 4470 个；元素边 75392
Primitive Array     | PASS | 22188 个；元素类型分布 [byte 19209, int 2943, char 10, long 11, short 8, boolean 2, float 2, double 3]
GC Root             | PASS | 共 989 条 / 去重 931 个对象；[jni_global 54, java_frame 68, sticky_class 856, thread_object 11]
Heap Dump Segment   | PASS | HEAP_DUMP=0 SEGMENT=19 END=1；段内不完整 0
Constant Pool       | PASS | 常量池条目 0 条；静态字段 3054 条；实例字段声明 1619 条
Class Loader 信息    | PASS | LOAD_CLASS=1016；loader=1；无 LOAD_CLASS 且无 CLASS_DUMP 的类 0 个
FACETS_TOTAL=11 FACETS_NOT_PASS=0 DEGRADED=0 FAIL=0 NOT_MEASURED=0
```

两点值得写进产品口径：① **HotSpot 不写 HPROF 常量池**（条目 0），因此「Constant Pool 面 PASS」的含义是「读得懂、且能区分『没有』与『读不出来』」；② 真实 dump 的 `idsize=8` 与 JDK 版本无关（见 §12 第 1 条），所以宽度臂只能由合成件承担。

### 8.2 §7.4 十项关键实验

| # | 实验 | 判定 | 关键实测 |
|---|---|---|---|
| E1 | 不同 Identifier Size | PASS | id8 `168/198/124/shallow 3 156 B`；id4 `168/198/124/shallow 2 112 B`；逻辑量与宽度无关 = true，字节量随宽度缩放 = true |
| E2 | 多种 Record 类型 | PASS | 43 790 条，识别 6 类顶层：UTF8 42 701 / LOAD_CLASS 1 016 / STACK_FRAME 41 / STACK_TRACE 12 / HEAP_DUMP_SEGMENT 19 / HEAP_DUMP_END 1 |
| E3 | 不完整 Record | PASS | 不完整 1 条；前缀仍交付 **29 个对象**；degraded=1、notes=1（未静默返回 0） |
| E4 | 超大 Array | PASS | peak payload buffer **4 430 B**（预算 4 MiB）；halt=None |
| E5 | 重复对象引用 | PASS | 重复 object id **139 次**；dump 计数 307 vs 去重 id 168 |
| E6 | 循环引用 | PASS | 回边 5 条；可达 124；环上终止无死循环 |
| E7 | 多 GC Root | PASS | 27 条记录 / 15 种类型 / 去重 24 个根对象 |
| E8 | 无法解析的类信息 | PASS | 无 CLASS_DUMP 的类 17 个；受影响实例仍计入 139；字段边按 undetermined |
| E9 | 文件截断 | PASS | 不完整 1 条；已解析对象 168 / 记录 87；差值进 notes[0] |
| E10 | 解析中断恢复 | PASS | 第 86 条（共 88）中断；checkpoint@5 470 B；前缀 29 对象；**续跑 56 项度量与一次性扫描逐数字相等，差异 `[]`** |

### 8.3 §7.5 六条通过条件

| # | 条目 | 判定 | 凭据 |
|---|---|---|---|
| C1 | 对象身份解析正确 | **PASS** | 合成臂真值内生对账 **16/16 项相等**；object id 去重 168/168（重复 0 次已报）；CLASS_DUMP/INSTANCE/两类数组各自计数 |
| C2 | 引用关系完整 | **PASS** | 边四源分解与真值同表对账（差异 0 项）：`instance 87 + objArray 95 + static 1 + classLink 15 = 198`；悬空引用**显式报告而非丢弃** |
| C3 | GC Root 分类正确 | **PASS** | `roots_by_type` 逐类对账 **15/15 相等**；15 类根全部有计数器；无效根（id=0）另计 0 条 |
| C4 | 不因超大对象数组导致不可控内存分配 | **PASS** | E4 = PASS；payload 缓冲按记录复用，六臂峰值 `[4 000 018, 11 754 144, 16 000 018, 32 000 018, 64 000 018, 128 000 018] B`；声明元素数先与段内剩余对账 |
| C5 | 能够报告不完整数据 | **PASS** | 畸形件 E3/E9 = PASS/PASS；真实臂 `malformed=false`；逐臂 `(degraded, notes)` = `[(0,0),(0,0),(0,0),(0,0),(0,1),(0,1)]`——注意 **H3/H4 的 note 非 0**，是 `--scale` 采集时的段末留痕，不是解析失败 |
| C6 | 解析过程具备内存预算和进度信息 | **PASS** | 预算 = `max_payload` 硬上限 + 段内声明先对账；进度样本数 `[10,2,10,10,10,11]`；驻留估计 `[8 717 880, 3 550 768, 36 654 040, 70 401 160, 4 169 840, 4 169 840]` |

### 8.4 §7.6 四条禁令（REFUSED 即通过）

P1 历史分配次数 / P2 完整生命周期 / P3 断言一定泄漏 / P4 历史分配调用栈 —— **4/4 REFUSED**，每条给出「能给什么」与「要它得走哪个数据源」。文案级校验：**判定段不含泄漏断言 = 符合**；出口类型锁 `LeakCandidate`（候选 + 证据链 + 置信度 + 反证条件）。这四条会原样成为 Stage 5 `analysis-memory::leak` 的产品文案约束。

### 8.5 §7.3 数据集四维

| 档 | 样本 | 对象数 | 引用边数（raw） | 文件大小 | Root 记录数 | 可达性 |
|---|---|---|---|---|---|---|
| H0 | synthetic-h0-id8 | 168 | 198 | 12 014 | 27 | 已测 |
| H0b | GD-P10/jdk21-all | 72 037 | 136 277 | 17 646 243 | 989 | 已测 |
| H0-跨JDK | GD-P10/jdk8-all | 38 090 | 72 968 | 12 285 547 | 523 | 已测 |
| H1 | GD-P11/jdk21-all | 534 635 | 852 709 | 57 636 805 | 989 | 已测 |
| H2 | POC-04-scale-h2 | 980 639 | 2 395 081 | 123 047 296 | 988 | 已测 |
| H3 | POC-04-scale-h3 | 11 094 134 | 19 518 981 | 674 058 566 | 988 | light 档未测（**不输出 0**） |
| H4 | POC-04-scale-h4 | 41 581 506 | 74 106 218 | 2 320 302 372 | 988 | light 档未测（**不输出 0**） |

§7.3 要求「至少 H0~H4」，本表以**对象数**为主轴：H3 = 11 094 134（千万级达成）、H4 = 41 581 506（4 158 万）。H3/H4 的可达性在 census 的 light 档不计算，故记 `NOT_MEASURED` 文案「light 档未测」而**绝不写 0**——这是 P4 §5.3「三词不等价」教训的直接落地。

## 9. 性能数据

| 臂 | 对象数 | 边数（raw） | 顶层记录 | 峰值 payload 缓冲 | 用时 | 折算 |
|---|---|---|---|---|---|---|
| synthetic-h0-id8 | 168 | 198 | 88 | — | 0.000 s | — |
| GD-P10/jdk21-all | 72 037 | 136 277 | 43 790 | 4 000 018 B | 0.03 s | ≈ 2.4 M 对象/s |
| GD-P10/jdk8-all | 38 090 | 72 968 | 12 091 | 11 754 144 B | 0.02 s | ≈ 1.9 M 对象/s |
| GD-P11/jdk21-all | 534 635 | 852 709 | 43 812 | 16 000 018 B | 0.21~0.22 s | ≈ 2.5 M 对象/s |
| POC-04-scale-h2 | 980 639 | 2 395 081 | 43 827 | 32 000 018 B | 0.49 s | ≈ 2.0 M 对象/s |
| POC-04-scale-h3 | 11 094 134 | 19 518 981 | 44 261 | 64 000 018 B | 1.96 s | ≈ 5.7 M 对象/s |
| POC-04-scale-h4 | 41 581 506 | 74 106 218 | 45 631 | 128 000 018 B | 7.30 s | ≈ 5.7 M 对象/s |

三条结论：

1. **吞吐近乎线性于对象数**，4 158 万对象 / 7 410 万边在 7.30 s 内完成两遍扫描 ⇒ 千万级 HPROF 解析不是瓶颈，瓶颈在下游建图与支配树（POC-09 §9）。
2. **峰值 payload 缓冲随档位翻倍而不是随对象数翻倍**（4 MB → 128 MB 恰好是读缓冲的档位阶梯），证实「缓冲按记录复用」——单条超大记录才是缓冲增长的唯一来源，因此 `max_payload` 是正确的预算旋钮（C4）。
3. **H3 起吞吐上升是采样假象**：H3/H4 由 `-Xmx` 抬高后 JDK 写入的实例比例变化（`[B`/`[I` 占比不同），字段边更稀疏。本 PoC **不把它当性能优化证据**，只作为「规模可达性」证据。

## 10. 正确性验证

1. **与真值内生臂全等**：合成件 15 项度量（selftest）+ 56 项 metrics（run）逐行 OK / 差异 0；`selftest` 用纯内存构造的最小 HPROF（class + static + instance + obj[] + int[] + sticky root），**不读任何夹具**，因此门禁档即使 `--no-poc` 之外夹具缺失也能证明表解析与守卫链路自洽。
2. **跨语言臂一致**：`hprof-census.py`（1 112 行 python）与 Rust census 在 GD-P10 上对象数 72 037 / 边数 136 277 / root 记录 989 三项**全等**；`facts.tsv` 的 11 行 `objects/edges/roots` 与之一致（第三份独立记录）。
3. **两遍扫描与建图臂的边数口径**（本轮修正）：初版直接把建图的 `edge_count()` 当「引用边数」与 census 比，在 GD-P10 上 FAIL（`136 277 vs 135 682`，差 **595**）。根因是**两个数不是同一个量**：census 记的是 dump 声明的槽位数（raw），建图只保留两端都存在（resolved）的边，`raw = resolved + dangling`。修正后统一按 raw 对账，并把证据串拆开展示为「边 136 277（= 建图 135 682 + 悬空 595）」，POC-09 的 E7 由 FAIL 转 PASS 且**不再掩盖悬空引用**。
4. **活体臂的时点口径**（本轮否证 B14）：`jcmd GC.class_histogram` 与 census top-15 系统性不等：

   | 类 | jcmd（活体） | census（dump） |
   |---|---|---|
   | `[B` | 9 234 / 2 414 720 B | 19 209 / 2 882 592 B |
   | `java/lang/String` | 9 148 | 11 107 |
   | `[I` | 1 134 / 4 046 024 B | 2 943 / 6 942 264 B |

   差异**方向一致且量级合理**——histogram 在 `GC.heap_dump` 之后采集，期间 workload 继续分配、且 `-all` 与默认根的可见性集合不同。因此本 PoC 把活体臂的定位从「逐数字 oracle」降级为**类名集合与存在性复核**（业务类 `MemoryWorkload$ChainNode/TreeNode/GarbageNode/SharedLeaf`、`java/lang/ref/{Weak,Soft}Reference` 两侧都出现 = 结构预期成立），并把这条口径写进 §12 与 P5 入口文档，防止 Stage 3 的产品验收又拿它逐数字判负。
5. **同源守卫是真的（本轮修复）**：`census_metrics` 原先带 `|| !f.ends_with("synthetic-h0-id8.hprof")` 的硬编码白名单，且比较的是 JSON 里的**文件名**而非 dump 名——两个条件叠加使守卫恒真。改为 `Path::new(f).file_name() != dump.file_name()` 后做了**反证实验**：把 id4 的 census 伪造进 id8 的 run，POC-09 的 E7 立刻从 PASS 翻成 `NOT_RUN`。教训：**守卫也要有自己的负例**，否则「有守卫」本身就是假绿。
6. **禁令可测**：P1~P4 不是注释里的承诺——判定表里出现 `REFUSED` 行即计入，缺一行则 `not_run>0` ⇒ 退出码 2；`--json` 产物含 `prohibitions` 数组（4 项），供机器复核。

## 11. 资源消耗

| 项 | 实测 | 说明 |
|---|---|---|
| 峰值 payload 缓冲 | 最高 **128 000 018 B**（H4 档，即读缓冲阶梯上限） | 按记录复用；单条记录 > `max_payload` 直接 `Budget` 拒绝 |
| 驻留估计（census 侧） | H0b 8 717 880 B / JDK8 臂 3 550 768 B / GD-P11 36 654 040 B / H2 70 401 160 B / H3、H4 4 169 840 B | census 是**两遍流式**，第一遍只累计计数，故 H3/H4 的驻留反而低于 H2（light 档不落 per-class 直方图） |
| 单文件最大读入 | 2 320 302 372 B（H4，2.16 GiB） | 流式顺序读，无 mmap、无全量反序列化 |
| 磁盘新增 | 代码 3 512 行 + 证据 6 份 < 90 KB；入库 `.hprof` 13 件（KB~17 MB） | 裁定 §3：H1~H4 一律不入库、由脚本重建 |
| 门禁耗时 | 步骤 23 主轮 < 1 s（不含 scale 档） | `--scale` 不入门禁默认轮，避免 7.3 s + 2 GB 磁盘依赖 |

## 12. 已知限制

1. **真实 32 位 HPROF 本机不可得**（新发现，须登记为 P5 偏差）：`facts.tsv` 与 census 一致显示 JDK 1.8.0_202（x86_64）产物的 `identifier_size` **仍是 8**。64 位 JDK 即使启用压缩 oop，HPROF 的 identifier 仍按机器字长写 8 字节。故 POC 计划 §7.4 第 1 项与 P5 裁定 §2「JDK 8 一份用来验 identifier size 32/64 两臂」**在字面上不可达**；32 位臂只由 `synthetic-h0-id4.hprof` 覆盖。E1 的双臂对账因此是「合成 × 合成」，**不是**「真实 × 真实」。
2. **无 MAT / jhat / VisualVM 交叉 oracle**：本机无网络、`jhat` 自 JDK 9 移除。按裁定 §2 以**三臂**（内生真值 / Python 独立实现 / 活体 histogram）替代，且第 4 节已证明第三条臂只能做类名级复核。结论因此是 `PASS_WITH_LIMITATIONS` 而非 `PASS`。
3. **H3/H4 的可达性与 per-class 直方图未测**：census 的 light 档只产四维计数，`unreachable` 在 `facts.tsv` 里为 `NOT_MEASURED`。可达性/支配树的千万级实测在 POC-09 §9（h2h3 资源专项）完成，本 PoC 不重复。
4. **JFR 分配追踪未开启**：所有 dump 均由 `jcmd GC.heap_dump` 产出，`STACK_TRACE=12 / STACK_FRAME=41` 只是 JVM 内部驻留的少量栈记录，**不含逐对象分配栈**。这不是缺陷（正是 P4 禁令的实证），但意味着「解析分配追踪型 HPROF」这一面**未被真实件覆盖**，只有 `malformed-*` 的合成路径覆盖。
5. **`STACK_FRAME` / `STACK_TRACE` 只计数不解析语义**：十一面不含它们；若要支持 `-alloc` 型 dump，Stage 3 需追加解析面并同步 §7.2 计数（当前 11 面是 §7.2 的逐字集合，不得私自扩面而不登记）。
6. **类加载器只做到「计数与归属」**：`LOAD_CLASS=1 016 / loader=1` 说明本 workload 是单 loader 场景；多 ClassLoader 的**同一类名多身份**只由合成件的 `MemoryWorkload$SharedLeaf` 重复定义覆盖（E5 关联），真实件未覆盖。Stage 3 落库需保留 `loader_id` 参与对象身份（对齐 JPA-02-004 §3.2「快照上下文」）。
7. **本 PoC 代码尚未 commit**：`poc/poc-04-hprof/` 与 `poc/poc-09-objectgraph/` 均在暂存区，随 Stage 0 收口 commit；门禁证据目录为 `docs/reports/evidence/<stamp>/`（Stage 0 终轮重跑后归档，中途轮次因并发编辑判 06/07 FAIL 已作废）。
8. **性能数字是单机单轮**：机器同时跑 IDE 与浏览器，用时波动 ±20%；吞吐折算只用于量级判断，不作为基线（正式基线走 `scripts/baseline.sh`，Stage 7）。

## 13. 风险分析

| 风险 | 影响 | 概率 | 缓解（已做/待做） |
|---|---|---|---|
| 真实 32 位件永久拿不到 | §7.4 第 1 项无法用真实件闭合 | 高 | 已在合成件闭合双臂；P5 入口文档记偏差（D-79 段后另立一条），并把「宽度是数据不是常量」写成结构级断言而非用例 |
| 边数双口径（raw / resolved）在产品侧混用 | 直方图与支配树数字不一致、用户看到两套数 | 高 | 已在 PoC 统一为 raw + 拆解展示；Stage 3 落库必须**两个字段都存**（`reference_edges_raw` / `resolved` / `dangling`），并在 `domain` 侧用不变量 `raw = resolved + dangling` 锁死 |
| 活体 histogram 被当成对账 oracle | 误判解析 FAIL | 中 | §10 第 4 条已把口径写死为「类名/存在性复核」；Stage 7 验收不得用逐数字判负 |
| 千万级解析在 16 GiB 机器上的下游放大 | OOM（解析本身已证明不是瓶颈） | 中 | 解析流式 + `max_payload`；真正的风险在建图（POC-09 R-FIT：节点 ≈27.4 B、边 ≈41.1 B ⇒ 16 GiB ≈ 6.28 亿节点），上界已给；Stage 4 必须走 CSR 紧凑索引（裁定 §4） |
| `--scale` 不进门禁默认轮 | 规模回归可能被遗忘 | 中 | 报告证据常驻 `POC-04-console-scale.txt`；Stage 7 门禁轮加 `--scale` 可选档并在 P5 清单登记磁盘前置（数据卷 48 GiB 可用，单轮 H2~H4 需 ≈ 3.1 GB） |
| HPROF 版本变体（1.0.0/1.0.1/其他厂商）未覆盖 | 兼容性面偏窄 | 低 | 三臂只覆盖 Temurin 21 + Oracle 8；§14 备选方案列出按 tag 分流的最小改造点 |

## 14. 备选方案

| 方案 | 为何不采 |
|---|---|
| 引入第三方 `hprof-rs` / 解析库 | 违反「零新增外部依赖」（裁定 §7，`--offline` 硬约束）；且第三方库普遍不做「Partial Result + 留痕」，C5 无法闭合 |
| 用 MAT 的 headless 应用做交叉 oracle | 本机无 MAT、无网络下载；退而求其次的 `jmap -histo` 已证只能类名级复核（§10 第 4 条） |
| 一次性读入整个文件再切片解析 | 2.16 GiB（H4）在 16 GiB 机器上会挤压下游建图驻留；现方案两遍流式，实测 H4 峰值缓冲仅 128 MB |
| 未知记录按「首个未知即失败」 | 会让 HotSpot 未来新增记录直接打挂产品；现策略是「跳过 + 计数 + 可配置严格度」，且未知计数是 C5 的一部分 |
| 截断件返回 `Ok(部分结果)` 而不带 `degraded` 标记 | 静默降级最危险：用户会把部分堆当成全堆。现在 `degraded` 与 `notes` 是分档计数，门禁可断言其值 |
| 按 tag 分流支持多版本 HPROF | 目前只有 1.0.2 的真实样本，无实测依据的分支是死代码；留到出现 1.0.1 样本时再加，并在 Stage 3 用 `Header` 面做单点扩展 |
| 把 H1~H4 dump 入库以便 CI 复现 | 违反裁定 §3 与 `.gitignore:33`；且 2.16 GiB 入库会摧毁仓库可用性。改为「sha256 + size + 重建脚本」 |

## 15. 结论

**PASS_WITH_LIMITATIONS**（退出码 0）。

- §7.2 十一面 **11 PASS**（`FACETS_TOTAL=11 / NOT_PASS=0 / DEGRADED=0 / FAIL=0 / NOT_MEASURED=0`）。
- §7.4 十实验 **10 PASS**；§7.5 六条件 **6 PASS**；§7.6 四禁令 **4 REFUSED**（REFUSED 即符合）。
- §7.3 H0~H4 五档齐备并给出对象/边/文件/Root 四维（H3 = 11 094 134 对象、H4 = 41 581 506 对象），未以文件大小替代复杂度。
- 三向对账（Rust 两遍扫描 / 建图臂 / Python census）**交集 330 项、差异 0 项**；活体臂按 §10 第 4 条降级为类名级复核。
- 限制共 8 条（§12），其中**必须进 P5 入口偏差台账**的是第 1 条（真实 32 位件不可得 → idsize=4 仅合成件覆盖）与第 2 条（无商业 Heap Analyzer oracle → 三臂替代，裁定 §2 已预告）。
- **没有一条限制动摇 P5 的技术可行性**：解析吞吐与内存预算已量化，输入侧的不确定性（宽度、悬空边、活体时点）已全部转为**显式口径**而非隐藏假设。

## 16. 架构决策建议

1. **`parser-hprof` 的对外契约必须是「两遍流式 + Partial Result」**：`Ok` 不代表数据完整。落库边界要携带 `(incomplete_records, degraded, unknown_records, unknown_subrecords, notes)`，并把 C5 的「分档计数」原样搬进 `jpa-parser-hprof`（先例：`parser-gc-log` 的 truncated 计数）。
2. **边数三口径同时建模**：在 `domain::HeapGraphSnapshot` 里 `reference_edges_raw` / `resolved_edges` / `dangling_edges` 三个量都要有，且用不变量 `raw = resolved + dangling` 做结构级守卫（对齐 Stage 2 的「结构级守卫优先于文档」）。**禁止只存一个「边数」**——本轮的 E7 假 FAIL 就是这么来的。
3. **`identifier_size` 建模为实例字段，不得进常量**：宽度影响 shallow/retained 的全部字节数（3 156 B vs 2 112 B），Stage 3 落库必须把它写进 dump 元数据并让 Stage 4~5 的度量消费它；跨宽度差值也是判定「同一 dump 的不同表示」的依据（对齐 JPA-02-004 §3.2 快照上下文）。
4. **对象身份 = (objId, snapshot, loader_id) 三元组**：E5/E6 表明重复 id 与多根是常态，Stage 2 的 `ObjectIdentity` 必须带快照上下文并提供显式否决入口（已在 plan Stage 2 落地，本条提供 PoC 侧理由）。
5. **§7.6 四禁令直接成为产品出口约束**：`analysis-memory` 的泄漏出口类型锁 `LeakCandidate`（含**反证条件**字段），CLI 与报告文案禁词由测试断言把守，PoC 的 4 条 `REFUSED` 文案可作为禁词测试的种子串。
6. **规模分档策略确认**：解析侧支持到 4 158 万对象无压力 ⇒ **不需要为解析引入 mmap/异步分片**。真正的降级点在 POC-09 的建图侧（B-1/B-2/B-3 三态），Stage 4 按「CSR 紧凑索引 + 预算三态」实现即可，无需分阶段持久化对象图。
7. **门禁接线已就位**：`scripts/quality-gate.sh` 新增 `23-poc-04` / `23b-poc-04-selftest` / `24-poc-09` / `24b-poc-09-selftest`，沿用「`rc ∈ {0,2}` **且**判定表标题串必须在日志出现」的防空跑判据，受 `--no-poc` 管辖（跳过时显式写 `SKIPPED(--no-poc)` 留痕），全程 `--offline`。后续轮次若删除 `poc/poc-04-hprof` 目录，步骤会随 `[[ -d ]]` 静默消失——因此 P5 收口清单里要检查这四个步骤是否仍在日志中出现（P4 的 21/22 曾靠这条拦住空跑）。
