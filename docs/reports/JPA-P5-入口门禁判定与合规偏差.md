# JPA-P5 入口门禁判定与合规偏差

依据 `JPA-09-005《分阶段实现计划》.md` §4.6「P5 入口条件」与 §3「额外强调的六条原则」（尤其原则 1「先闭环再扩展」、原则 2「门禁前置」、原则 6「每阶段可发布」）；PoC 判据取自 `JPA-09-004《技术验证与 PoC 计划》.md` §7（POC-04）与 §12（POC-09）；判定用语取自 `JPA-09-001` §16.5；上一轮出口状态取自 `JPA-P4-入口门禁判定与合规偏差.md` §5 与 `JPA-P4-首轮交付物清单.md`。

本文件是 **P5 Stage 0 的出口证据**：它逐条回答「P5 的入口条件到底成立没有、不成立的那一条按什么口径处置」，并把 P5 计划的七条架构裁定写成文字而不是留在对话里。**本文件不宣布任何版本、不翻转任何产品导航、不改动任何 `crates/*` 代码**——Stage 0 的边界正在于此。

## 0. 一句话结论

**P5 的两条入口条件：一条按偏差处置（M3 未达成，版本仍停 `0.5.0`）、一条按 PASS_WITH_LIMITATIONS 满足（POC-04 / POC-09 已实跑并归档，限制 8+8 条逐条披露）；深度分析门禁的 POC-04/09 四步（`23/23b/24/24b`）已接入并实跑。据此 P5 的库能力侧（Stage 1~6 的 3 个新 crate、HPROF 解析、对象图/支配树/热点/泄漏、GC 指标、CLI 出口）可以开工；产品可见性侧（`app-desktop` 内存页导航、`0.5.0 → 1.2.0` bump）冻结至 M3→1.0.0 收口轮。**

同时必须写在前面的两句实话：① **DoD-1 原文的「与成熟 Heap Analyzer 交叉验证一致」在本机不可按字面执行**（无 MAT / jhat / 网络），已按裁定 §2 用三臂替代，并把第三条臂的强度从「逐数字 oracle」下调为「类名级复核」——POC-04 实测证明 `jcmd GC.class_histogram` 取的是 dump 之后的另一时刻。② **裁定 §2 第③臂「JDK 8 一份用来验 identifier size 32/64 两臂」在字面上不成立**：64 位 JDK 即使开压缩 oop，HPROF 的 `identifier_size` 仍写 8 字节，本机两份 JDK 产出的真实 dump 同为 8；32 位臂只由合成件覆盖（D-82）。

## 1. 入口条件逐条判定

`JPA-09-005:348` 原文：

> **入口条件**：M3 达成；POC-04、POC-09 PASS（含 H0–H4 数据集基准与 Retained Size 交叉验证）。

| # | 入口条件 | 判定 | 权威证据 |
|---|---|---|---|
| E1 | **M3 达成** | **未达成 → 按偏差 D-80 处置** | `Cargo.toml:13` 现为 **`0.5.0`**，1.0.0 从未宣布；P4 清单 §1.1 裁定 C 与 P4 入口文件裁定 §1 已把「产品可见性冻结」定为跨轮口径；HEAD `0a5cede` 之后 P4 的七个分析/UI WP 仍未启动 |
| E2 | **POC-04 PASS** | **PASS_WITH_LIMITATIONS**（退出码 0，门禁直接通过）：§7.2 十一面 **11 PASS**、§7.4 十实验 **10 PASS**、§7.5 六条件 **6 PASS**、§7.6 四禁令 **4 REFUSED**；限制 8 条 | `poc/reports/POC-04-实验报告.md` §8/§15；`poc/reports/data/POC-04-console.txt`（`FACETS_TOTAL=11 FACETS_NOT_PASS=0 FAIL=0 NOT_MEASURED=0`）、`POC-04-console-scale.txt`（7 臂、两臂交集 330 项差异 0）、`POC-04-result.json`、`POC-04-selftest.txt` |
| E3 | **POC-09 PASS** | **PASS_WITH_LIMITATIONS**：合成臂 **73/73 PASS（rc=0）**×2（id8 / id4）；真实件 GD-P10 **35 PASS / 3 CONDITIONAL / 0 FAIL / 10 NOT_\*（rc=2，门禁视为通过）**；`selftest` **21/21**；§12.5 五条在真值臂上 **5/5 PASS** | `poc/reports/POC-09-实验报告.md` §8/§15；`poc/reports/data/POC-09-h0-id8.txt`、`POC-09-h0-id4.txt`、`POC-09-gd-p10.txt`、`POC-09-selftest.txt`、`POC-09-resource-h2h3.txt` |
| E4 | **含 H0–H4 数据集基准** | **达成**：五档齐备且以**对象数**为主轴 —— H0 168 / H0b 72 037（真实）/ H0-跨JDK 38 090 / H1 534 635 / H2 980 639 / H3 **11 094 134** / H4 **41 581 506**，每档带对象数、引用边数、文件大小、Root 数四维 | `POC-04-console-scale.txt` 的「§7.3 数据集四维」表；`tests/fixtures/hprof/facts.tsv`（11 行全 `COLLECTED`，与 census 一致） |
| E5 | **含 Retained Size 交叉验证** | **达成（三臂替代原「成熟 Heap Analyzer」）**：逐节点 retained 在臂①（2 298 行 golden）+ 臂②（Python 847 行，聚合 + 逐节点 + 定义法核算 `ref_bruteforce_mismatches=0`）+ 臂③（Rust LT + 不变量）三处全等；`G-3 168/168`、`X-NODE 逐节点 retained 差异 0`、`INV root_retained=sum_reachable=4 496 B` | `POC-09-h0-id8.txt` 第 12/27/51/66 行；`POC-09-h0-id4.txt` 同结构（`retained_bytes_super_root=3 976 B`，宽度不同而结构相同） |
| E6 | **深度分析门禁中 POC-04/09 部分满足** | **达成**：`scripts/quality-gate.sh` 新增 `23-poc-04` / `23b-poc-04-selftest` / `24-poc-09` / `24b-poc-09-selftest` 四步并已实跑 | 见本文件 §4 |

**关于 E2/E3 为什么是 PASS_WITH_LIMITATIONS 而不是 PASS**：`JPA-09-004` §22.2 的结论分类里 PASS_WITH_LIMITATIONS 是「满足主要目标，但存在限制」的合法结论。两条 PoC 的主要目标（能否解析、支配树对不对、16 GiB 撑不撑得住）**全部有实测数字支撑**；不成立的是三条**外部前提**——成熟 Heap Analyzer 不可得、真实 32 位 dump 不可得、第②臂 Python 无法规模化到千万级。把这三条吞掉写成 PASS，就会让「Retained Size 与厂商级工具一致」这一**从未被验证**的命题进入 P5 的 DoD。这正是 P4 裁定 §2「PoC 判定诚实性优先于门禁绿灯」与 P3 **D-44** 确立的先例：**能力边界必须与结论同处，不能只写在「已知限制」小节里**。

**关于 E3 真实件的 3 条 CONDITIONAL**：GD-P10 上 P-1/P-2/P-3 只能 CONDITIONAL、A-4/A-6/A-7/A-8 只能 NOT_RUN，根因是**真实 dump 没有内生真值**（臂①不存在）。PoC 选择记 NOT_RUN 而不是换一个更松的判据凑 PASS——这一取舍本身是裁定 §2 的执行结果。

## 2. 七条关键裁定（本文件的正题）

以下七条是 P5 计划的决策门，逐条给出**内容 / 依据 / 落地位置 / 失效条件**。「本文件即首立处」，P5 收口清单是汇总处，两处内容必须一致、以本文件为准。

### 裁定 §1 —— 新建 3 个 crate，不是计划写的 2 个

**内容**：P5 建 `parser-hprof` + `analysis-memory` + **`analysis-gc`** 三个 crate。

**依据（是依赖事实而非偏好）**：`JPA-09-005` §4.6 说「充实 `analysis-gc`」，但实测 `crates/` 下 21 个目录**没有 `analysis-gc`**（`JPA-09-005:285` 把它列在 P3 新建清单，而 WP-P3-008 实际被推迟）。若把 GC 指标/效率塞进 `analysis-memory`，一个 crate 就要同时承载 JPA-04-004/005（对象图）与 JPA-04-006（GC 引擎）两个规范域，且 `JPA-09-003:629` 已给 `analysis-gc` 独立职责行。

**落地位置**：Stage 1 脚手架（根 `Cargo.toml [workspace.dependencies]` + 架构守护五处接线，见 plan Stage 1）；`crates/data-format/src/builtin.rs` 由 4 个解析器增至 5 个。

**此偏离 §4.6 字面之处登记为 D-79。** 失效条件：无（这是 P5 的结构性决定，P6/P7 沿用）。

### 裁定 §2 —— 交叉验证三臂替代「成熟 Heap Analyzer」

**内容**：DoD-1 的「与成熟 Heap Analyzer 交叉验证一致」按三臂执行，任一臂不得冒充另外两臂：**① 内生真值臂**（自写 HPROF 字节生成器构造已知对象图，Retained Size 由构造时直接给出，逐字节对账）；**② 独立第二实现臂**（Python 参考实现，独立于 Rust 的 LT 与 DFS，跑同一份 HPROF 比对象数/边数/可达集/idom/retained）；**③ 活体复核臂**（`jcmd <pid> GC.class_histogram` 比类直方图）。结论判 **PASS_WITH_LIMITATIONS** 并逐条披露。

**实测结果与两处修正**：

- 臂① **超额达成**：`tests/golden/memory/synthetic-h0-id{4,8}.expected.yaml` 各 2 298 行，逐节点 Shallow/Retained/idom/hops/路径序列 + 9 类形状断言 + 12 项 summary，**73/73 全 PASS**。
- 臂② **达成但受规模限制**：`poc/poc-09-objectgraph/reference/dominator_ref.py` 847 行，独立实现（DFS + 迭代支配集交集 + 暴力定义法核算），在 H0 上逐节点全等、在 GD-P10 上退化为「聚合 14 行 + 抽样 10 节点」；H1 已需 134.00 s / 693 239 808 B ⇒ **大档无逐节点交叉**（D-84）。
- 臂③ **强度低于原文预期**：实测 histogram 与 census 系统性不等（`[I` 1 134/4 046 024 B vs 2 943/6 942 264 B、`[B` 9 234 vs 19 209、`String` 9 148 vs 11 107），根因是**采样时点不同**（histogram 在 `GC.heap_dump` 之后）。故本裁定把臂③的定位明确写为**类名集合与存在性复核**，**不得用于逐数字判负**（D-83）。

**落地位置**：POC-04 报告 §2/§10/§12、POC-09 报告 §2/§8.2/§12；Stage 3 的解析验收与 Stage 5 的 retained 验收一律按三臂口径出判据。

### 裁定 §3 —— HPROF 大文件不入库，只入库可再生线索

**内容**：H1/H2/H3/H4 一律磁盘不入库，由 `tests/fixtures/scripts/collect-hprof.sh` 重建；`INDEX.csv` 记 sha256 + size + expected_summary。只有 H0 入库。

**执行与复算（P4 PD-14 的直接教训：`git add` 与 `git ls-files` 必须复算，不能靠印象）**：

- **先改 `.gitignore`（`:33` 的 `tests/fixtures/**/raw/*.hprof` 增加受控例外）再落盘夹具**，否则「夹具已入库」是假话。
- `git ls-files` 实测：`tests/fixtures/hprof/` 下 **131 件**受版本管理，其中 **`.hprof` 13 个** = 10 份 `synthetic/malformed-*.hprof` + `synthetic-h0-id4.hprof` + `synthetic-h0-id8.hprof` + **GD-P10 `raw/heap-jdk21-all.hprof`（17 646 243 B）**；`tests/golden/memory/` **13 件**。
- GD-P10 的 sha256 `4f68f134…0850` 与磁盘实测 17 646 243 B **一致**（INDEX.csv 已改状态）。
- GD-P11 / POC-04-scale-h{2,3,4} 三目录各 8 件**只入库元数据与 census 原始件**，`.hprof` 本体不入库（H2 117 MB / H3 643 MB / H4 2.16 GB）。

**落地位置**：`tests/fixtures/INDEX.csv`（GD-P10/GD-P11 状态由 `PLANNED` 改写并经 `awk -F, '{print $NF}'` 复算，与文件实测一致）；Stage 0.1 交付物见 §5.1。

### 裁定 §4 —— 16 GiB RAM 是本轮最硬的上界，分析层不得持有 domain 对象全量

**内容**：`analysis-memory` 的图必须是紧凑索引结构（`u32` 节点索引 + CSR `offsets: Vec<u64>` / `targets: Vec<u32>` + `shallow_size: u32`），LT 数组逐项预算写进 POC-09 报告；`domain::HeapObject` 只允许出现在落库边界，不得常驻千万级副本。

**实测结论（本裁定已从「约束」升级为「已验证方案」）**：

| 项 | 实测 |
|---|---|
| 布局 | CSR + `u32` 索引，POC-09 已按此实现并跑通 11 094 135 节点 / 19 518 386 边 |
| LT 九变量逐项预算 | 见 POC-09 报告 §11.3：`dfs_num/parent/idom/ancestor/label/bucket_head/bucket_next/vertex/semi` 各 4 B，`pred` = 8 B/节点 + 4 B/边；H3 档 **LT+CSR 合计 662 977 090 B = 0.617 GiB（59.8 B/节点）** |
| 结构选择证据 | `bucket` 若用 `Vec<Vec<u32>>`，H3 仅桶头 +266 259 240 B（0.248 GiB）⇒ 已改链式平表；DFS 与 `compress` 全迭代（递归会在最大档溢出） |
| 实测上界（保守） | **R-BIND：153.0 B/节点 ⇒ 8 GiB ≈ 5 614 503 万节点、16 GiB ≈ 11 229 万节点 ≈ 1.98 亿边** |
| 实测上界（乐观，禁止外传） | R-FIT 的 27.4 B/节点 ⇒ 6.28 亿节点——**乐观 5.6×，不得作为产品承诺**（D-85 / R-46） |
| 全链路实测 | H3 档 build+LT **5 395 ms / 累计峰值 1.58 GiB**；GD-P10 4 ms（Rust）vs 5.77 s（Python 臂） |
| 超预算三态 | B-1 接受 / B-2 溢写降级（`edges=3 degraded=1 notes=1`）/ B-3 拒绝（`节点 已用 1 015 / 上限 3`）**全部实测可达** |

**未达标项的诚实记录**：H3 达成（11 094 134 对象）；H4（41 581 506 对象）**只在 POC-04 解析侧达成**，建图与 LT 未在 H4 上跑（16 GiB 机器上按 153 B/节点推算 H4 需 ≈ 6.0 GiB 图驻留 + 解析峰值，风险过高）。按 plan 的 JPA-08-004 §3.3 第 6 条纪律，**没有用「重复相同记录」凑对象数**，H4 的图侧一律记 `NOT_REACHED`（POC-09 的 R-FILE 只列 H2/H3）。

### 裁定 §5 —— 引用强度只标证据、不猜语义

**内容**：HPROF 不直接标注强/软/弱/虚，只能从 `java.lang.ref.*` 的类结构与字段位置给出**证据**；可达性策略必须是**显式输入参数**（JPA-04-004 §5.3）而非默认值。延续 P4 §8.4「不得按字段名判定」。

**PoC 证据**：`--policy strong|weak-in` + `--compare-policy` 使同一次 run 内建两次图、跑两次 LT，断言 **idom / retained 全等**（E6：`policy=0 idom 差异=0 retained 差异=0`；`ST-WEAK`：图一致=true 支配一致=true）；`ST-WEAK2` 证明弱引用证据集**只在 weak-in 下统计**（strong=0 / weak-in=1）；`X-POLICY` 行额外验第②臂回显的 policy 与本臂一致（防两臂语义不同而无人察觉）。

**限制**：证据只覆盖 `java.lang.ref.*`；`ClassLoaderData`、JNI global、finalizer 队列等 JDK 内部弱语义结构未被识别（HPROF 本身不标注）。⇒ 产品侧必须允许「证据不全」这一状态，**不得给「已完整识别弱引用」的印象**（POC-09 §12 第 6 条）。

**落地位置**：Stage 2 `domain::ReachabilityPolicy`（与引用强度的相容矩阵作为结构级守卫）；Stage 4/5 的图构建入口一律显式接收策略参数。

### 裁定 §6 —— 版本继续停 0.5.0，导航继续冻结

**内容**：延续 P4 清单 §1.1 裁定 C 与 P4 入口文件裁定 §1 —— M3→1.0.0 从未宣布，M5=1.2.0 只在 M3 收口后 bump；P5 交付**库能力 + CLI 出口**，`app-desktop` 的内存页导航**不翻转**（P4 D-61 同口径）。

**确切范围**：

| 动作 | P5 是否执行 | 理由 |
|---|---|---|
| 新建 `parser-hprof` / `analysis-memory` / `analysis-gc` 及测试 | **执行** | 库能力，不构成用户可见行为 |
| `data-format` 门面注册第 5 个解析器 + 架构守护接线 | **执行** | 库能力的出口自洽性，且是硬门禁 |
| `jpa memory analyze` / `jpa gc analyze` 等 CLI 子命令 | **执行** | CLI 是 P5 交付的出口面；输出必须带限制声明与 `confidence` |
| `app-desktop` 加内存页 / `heap` 视图、`nav.rs` 翻 `IMPLEMENTED` | **不执行** | 属产品可见性，M3 未收口即翻转会交付一个「M3 七 WP 未启动」却带内存页的 1.x |
| `Cargo.toml:13` 版本 bump | **不执行** | 跳过 1.0.0 跨版会让对外接口沉默跨版（原则 6） |

**失效条件**：M3→1.0.0 一旦收口，本冻结自动解除，翻转动作归入那一轮或 P5 清单登记的后续轮。**不得**用「P5 已经做完」反向推定 M3 已达成。

### 裁定 §7 —— 本轮不建 `analysis-core`、不引入任何新外部依赖

**内容**：P5 不建 `analysis-core` 抽象层；`--offline` 是硬约束，**零新增外部 crate**；`analysis-memory` 与 `analysis-gc` 的共享契约一律落 `domain`。

**依据**：延续 P4 裁定 §3——共享契约要等出现**第二个**消费者且两侧都稳定之后才成型。P5 的两个 analysis crate 共享的是 `domain::profile::ComparabilityVerdict`（`profile.rs:1865`，JPA-09-005 §5.2 明令 P5 差分**与 P4 共用同一 verdict 口径**、不得另建第二套）与新增的 `domain::memory` / `domain::gc` 类型，都是**已有/新建的领域类型**而非分析实现；先抽基类是把两个尚未稳定的实现强行对齐，属投机抽象。

**PoC 侧的实证**：POC-09 里唯一被两个消费者（`dominator.rs` 的 LT 与 `cross.rs` 的对账）共享的是纯函数与不变量集合，用**测试断言**（`ST-*` 三向一致、`INV` 三条）证明「判据没有第二处实现」，而不是用基类证明。

**连带禁边**：`analysis-memory` 与 `analysis-gc` 之间**不得**互相 `use`（JPA-09-003 §5.3 禁 Analysis A→B 私有实现）。堆快照差分与 GC 前后对比消费的 verdict 落 `domain`。

**零新增依赖的实际证据**：`poc/poc-04-hprof/Cargo.toml` 依赖段为空（只用 `std`）；`poc/poc-09-objectgraph` 只用 workspace 内已有的 `serde`/`serde_json`；全程 `cargo build/test/clippy --offline` 通过（门禁日志 `06/07/08`）。

## 3. 偏差登记

编号沿用 P4 清单 §5 的 `D-nn` 序列（**实测已用到 D-78**，`PD-` 已用到 **PD-14**，`R-` 已用到 **R-45**），本文件是 P5 偏差的**首立处**，最终由 `docs/reports/JPA-P5-首轮交付物清单.md` §5 汇总接续。

### 3.1 产品/范围偏差（D）

| ID | 偏差 | 影响 | 处置 | 关闭条件 |
|---|---|---|---|---|
| **D-79** | **P5 新建 3 个 crate 而非 §4.6 字面的 2 个**（`analysis-gc` 从未建立） | 触碰架构守护的 crate 名单与集合相等断言（`roster` 21→**24**），须先让守护测试就位再写业务码 | 按**裁定 §1** 执行；Stage 1 单独可回退 commit；`parser_and_analysis_crates_may_not_reach_the_entry_points` 必须实跑证明前缀纳管真命中 | Stage 1 完成且 `architecture_guard` 全绿 |
| **D-80** | **M3 未达成即进入 P5**：1.0.0 从未宣布，`version` 停在 `0.5.0` | 违反 §4.6 入口条件第 1 项与 §3 原则 1 | 按**裁定 §6** 解耦：只推进库能力 + CLI，产品可见性冻结；本文件即书面处置 | M3 收口并宣布 1.0.0 的那一轮 |
| **D-81** | **POC-04 / POC-09 判 PASS_WITH_LIMITATIONS 而非 PASS**：§12.4「使用独立实现**或成熟 Heap Analyzer**」的后半在本机不可得（无 MAT / jhat / 网络） | DoD-1 原文的「与成熟 Heap Analyzer 交叉验证一致」无法字面闭合 | 三臂替代（裁定 §2）；四份判定表 + JSON + console 三处同源披露限制；门禁按 rc ∈ {0,2} 通过 | 取得任一成熟 Heap Analyzer 后复跑 POC-09 的交叉层 |
| **D-82** | **真实 32 位 HPROF 不可得**：`facts.tsv` 与 census 一致显示 JDK 1.8.0_202（x86_64）产物的 `identifier_size` **仍为 8**——64 位 JDK 即使开压缩 oop 也按机器字长写 id | 裁定 §2 第③臂「JDK 8 一份用来验 identifier size 32/64 两臂」**字面不可达**；宽度臂退化为「合成 × 合成」 | `synthetic-h0-id4.hprof` 承担 32 位覆盖（`E1`/`X-REF ref_identifier_size=4` 均 PASS）；把「宽度是数据不是常量」写成结构级断言（`ObjectIdentity` 带 `identifier_size`，跨宽度 shallow 必不同）而非依赖真实件 | 环境项（需真正的 32 位 JDK 或 32 位 dump 样本），非编码项 |
| **D-83** | **活体臂只能做类名级复核**：`jcmd GC.class_histogram` 取的是 dump **之后**的时刻，与 census 逐数字系统性不等 | 「唯一能拿到的厂商级独立 oracle」强度低于预期；若按逐数字判负会得出假 FAIL | 明确降级口径并写进两份报告（POC-04 §10 第 4 条）；三臂的逐数字强度由臂①承担 | 采集侧改造（dump 前后各取一次 histogram 并取交集）或换 oracle |
| **D-84** | **第②臂 Python 无法覆盖大档**：H1（53.5 万对象）已需 134.00 s / 661 MiB；H2/H3 无逐节点交叉 | 千万级图上只剩单臂 + 聚合级双臂，交叉验证强度随规模衰减 | 大档判据限定为**聚合级**（n/e/不可达数与 census 一致）并写明；上界测算只依据 Rust 实测 | 环境项（更大内存）或引入可规模化的第二实现 |
| **D-85** | **R-FIT 给出的资源上界乐观 5.6×**：拟合自变量 `n` 与 `e` 在每点 2 边的构造上共线，系数不可分辨；且 `cn` 只覆盖 CSR+LT 解析口径下限 | 若照此对外承诺「16 GiB 可容 6.28 亿节点」，用户在约 1/5 规模即 OOM | 新增 **R-BIND** 行（真实档位实测 153.0 B/节点 ⇒ 16 GiB ≈ **1.12 亿节点 / 1.98 亿边**）并让 P-4 证据串指向它；两条口径都留在日志里 | Stage 4 落地时把预算默认值改为 153 B/节点，并出 `resource_budget` 实测数 |
| **D-86** | **两臂 shallow 口径未统一**：POC-04 报 `shallow_payload`（不含对象头）3 156 B、POC-09 报 `shallow_bytes_total`（含 16 B 定长头）5 896 B，换算后仍差 **52 B 未溯源** | 类直方图字节数与 retained 可能出现两套说法，用户看到的数字互相打不上 | 已在 POC-09 §10.3 / §12 第 5 条书面披露；Stage 3 先用共享的 `domain::SizeAccounting` 定义统一为同一个可复算公式，再谈对账 | Stage 3 落库前给出「同一 dump、两臂、同一字段」的逐项复算 |
| **D-87** | **H4 档只在解析侧达成**（41 581 506 对象 / 74 106 218 边），建图 + LT 未在 H4 上实测 | §12.5 第 4 条的「大图处理符合资源预算」在 4 158 万对象档只有**推算**（≈6.0 GiB 图驻留），无实测 | 记 `NOT_REACHED` 并给原因；上界由 R-BIND 外推而非由 H4 实测 | 环境项：更大内存机器或分块/溢写实现（Stage 4 若引入）后补测 |
| **D-88** | **门禁步骤 24 只跑 id8 一臂**；id4（宽度臂）与 GD-P10（真实件臂）为手工取证档 | 宽度与真实件两条回归在自动门禁中失守，`POC-09-h0-id4.txt` / `POC-09-gd-p10.txt` 靠人工重跑 | 在 P5 收口清单登记该缺口；`--scale` 与真实件臂列为「报告轮」；后续可扩为 24c/24d（须权衡门禁时长与 GD-P10 的 5.77 s ref 臂） | Stage 7 门禁轮定档时决定扩步或书面接受 |

### 3.2 纪律偏差（PD）

| ID | 纪律偏差 | 事实 | 纠正措施 |
|---|---|---|---|
| **PD-15** | **一次性驱动脚本写进了仓库根**（`.tmp-collect-block.sh`） | 违反「一次性件落 `/tmp`，仓库只留可复现的正式脚本」纪律，且该文件被用户拒绝 | 所有临时驱动/补丁一律写 `/tmp/*.py`；仓库内只保留 `tests/fixtures/scripts/{collect-hprof.sh,gen-synthetic-hprof.py,gen-hprof-golden.py,hprof-census.py,verify.sh}` 这类可复现件 |
| **PD-16** | **编辑 `scripts/quality-gate.sh` 时用 `unicode_escape` 转码**，导致整段中文注释变 mojibake | 一次补丁即污染 800+ 行的门禁脚本（P4 起冻结的步数与措辞是权威口径，不可被乱码改写） | 回滚重做（先 `git diff | grep -c '^-[^-]'` 证明只删 1 行、再 `git checkout HEAD --`）；后续对含中文的源文件**只用字面 UTF-8 的编辑工具**，转义类编码一律禁用 |
| **PD-17** | **补丁脚本先 `open(p,'w')` 再算内容**，`join` 抛异常时文件已被截为 0 字节（`facets.rs`） | 一次误操作抹掉了 1.4 万字节源码，靠 `git checkout --` 从暂存区恢复 | 纪律：**先把整段新内容算成字符串，再打开文件写**；写后立即 `wc -c` 复核非零 |
| **PD-18** | **门禁轮与源码编辑并发**，导致 `06-poc-fmt` / `07-poc-clippy` FAIL，该轮证据作废 | `docs/reports/evidence/20261202T134056Z/` 那一步的 06/07 不能代表最终代码状态 | 纪律：**代码冻结后再跑权威门禁轮**；作废轮在 §4 显式标注，不静默删除（保留可追溯性） |

### 3.3 技术风险（R，接续 P0 风险登记表）

| ID | 风险 | 等级 | 触发条件 | 缓解 |
|---|---|---|---|---|
| **R-46** | 产品侧沿用 R-FIT 口径报「16 GiB 可容 6.28 亿节点」 | **高** | Stage 4/CLI 直接引用旧上界 | 预算默认改 153 B/节点（保守），输出同时给两值并标注口径；Stage 7 验收检查文案 |
| **R-47** | 千万级图驻留 + `entity_store` 落库驻留**叠加**超预算 | 中 | Stage 3+Stage 4 在同一进程内串起来跑 H3 | 「建图即落库、图只留索引」的流水线；用 R-CURVE 斜率做预算回归（先例 D-P4-05） |
| **R-48** | 大档缺逐节点交叉验证（D-84） | 中 | 用户拿真实千万级 dump 遇到 retained 偏差 | 大档只做聚合级对账并如实标注；合成件上算法已逐点证明 |
| **R-49** | 短路径多解语义在产品侧被简化成「任取一条」 | 中 | Stage 4 `paths.rs` 图省事 | golden 已钉死 `shortest_path_count` 与样本序列；`G-7/G-8/E9` 进门禁步骤 24 |
| **R-50** | 边数三口径（raw / resolved / dangling）在产品侧混用 | 高（已在本轮实际发生一次） | 直方图与支配树数字不一致 | 三口径全部建模 + 不变量 `raw = resolved + dangling`（Stage 2 结构级守卫） |
| **R-51** | `--scale` 不入门禁默认轮 → 规模回归失守 | 中 | 后续轮改了解析却没跑大档 | 报告轮原始件常驻 `poc/reports/data/POC-0{4,9}-*`；Stage 7 视机器预算决定是否扩档 |
| **R-52** | HPROF 版本变体（1.0.0 / 1.0.1 / 其他厂商）未覆盖 | 低 | 接入非 Temurin/Oracle 的 dump | `Header` 面是单点扩展位；出现新样本时再分流并登记 |

## 4. 深度分析门禁接入（E6 的证据）

`scripts/quality-gate.sh` 在既有 `22b-poc-10-selftest` 之后新增四步，沿用 16~22 的防空跑逻辑（**退出码 0/2 都算通过 + 日志必须出现判定表标题**），受 `--no-poc` 管辖，全程 `--offline`；`bash -n` 校验通过，净变更 **+37 / −1**。

| 步骤 | crate | 子命令 | 探针串（`grep -qF`） | 实测 rc | 实测日志 |
|---|---|---|---|---|---|
| `23-poc-04` | `poc-04-hprof` | `run --console poc/reports/data/POC-04-console.txt --json poc/reports/data/POC-04-result.json` | `── §7.5 通过条件 ──` | **0** | `POC-04-console.txt:39` 命中 |
| `23b-poc-04-selftest` | `poc-04-hprof` | `selftest` | `── §7.5 通过条件 ──` | **0** | `POC-04-selftest.txt` 命中（不读任何夹具，C1~C6 记 `NOT_MEASURED` 而禁令臂仍 REFUSED） |
| `24-poc-09` | `poc-09-objectgraph` | `run tests/fixtures/hprof/synthetic/synthetic-h0-id8.hprof --synthetic --policy strong --compare-policy --golden … --ref-script … --census-json poc/reports/data/POC-04-result.json --resource-log poc/reports/data/POC-09-resource-h2h3.txt` | `§12.3 八项算法 + 三臂对账判定表` | **0** | `POC-09-h0-id8.txt:7` 与 `:83` 命中（73/73 PASS） |
| `24b-poc-09-selftest` | `poc-09-objectgraph` | `selftest` | `构造图自测表 汇总` | **0** | `POC-09-selftest.txt:3`/`:25` 命中（21/21 PASS） |

设计取舍与必须知道的耦合：

- **默认档不带 `--scale`**：`23-poc-04` 一轮 < 1 s 即覆盖「合成件两臂 + GD-P10/GD-P11 真实 dump」；H2/H3/H4（合计约 3.1 GB 磁盘）属报告轮，与 `22-poc-10` 的 `--quick` 同一口径（P3 **D-49 / R-37** 的 16 GiB 机器预算）。规模档的证据常驻 `POC-04-console-scale.txt`，缺失时步骤不 FAIL 但报告数字无来源——故 §5.1 的交付物清点把它列为必检项。
- **步骤 24 依赖步骤 23 的产物**：`--census-json poc/reports/data/POC-04-result.json` 是 E7 的对账臂；若只跑 24 而 JSON 缺席或 `metrics` 键不存在（早于本轮 fix 的旧 JSON 就没有该键），E7 记 `NOT_RUN` 而不是静默 PASS。这是**有意的顺序耦合**，已在 `quality-gate.sh:787-804` 的注释里写明。
- **两个 `selftest` 档的存在理由**：夹具全部缺席时也必须能证明「解析行为 / 支配算法」自洽。只有 `run` 一档的话，门禁绿可能只是「读到了夹具」而不是「逻辑对」（P3 的 `12-poc-07` 踩过的坑）。
- `--no-poc` 分支同步登记 `23/23b/24/24b-poc-run=SKIPPED(--no-poc)`，跳过有据可查而不是静默。
- **步骤存在性是脆弱的**：四步都在 `if [[ -d poc/poc-0x-… ]]` 下，目录被删则步骤**静默消失**。P5 收口清单必须检查这四行仍在门禁日志中出现（P4 的 21/22 就是靠这条拦住空跑的）。
- **作废轮**：`docs/reports/evidence/20261202T134056Z/` 的 `06-poc-fmt` / `07-poc-clippy` 为 FAIL（PD-18 并发编辑所致），该轮**不作出口证据**；**权威轮已跑完并归档为 `docs/reports/evidence/20261202T141908Z/`**（代码冻结后重跑，`结论=PASS`、`证据时效=FRESH`、`src_digest=0584f20944a066a5`），见 §5.2 末段。

## 5. Stage 0 交付物清点与出口门判定

### 5.1 交付物

| 计划条目 | 交付物 | 状态 |
|---|---|---|
| **0.1** HPROF 数据集 | `tests/fixtures/workload/MemoryWorkload.java`（602 行：单链 / 树 / 多父 / 循环 / 超大 Object & Primitive Array / 多 GC Root / 多支配层级 / 不可达 / `Weak\|Soft\|PhantomReference` / 多 ClassLoader）；`tests/fixtures/scripts/collect-hprof.sh`（354 行，`jcmd GC.heap_dump [-all]` 双 JDK，臂序 all→default→histogram）；`gen-synthetic-hprof.py`（1 263 行，按 JPA-03-007 §3.2~§3.6 直写字节 + §7.4 十类畸形件）；`hprof-census.py`（1 112 行，跨语言独立臂）；`gen-hprof-golden.py`（602 行）；`GD-P10-…-small/`（32 件，入库）与 `GD-P11-…-medium/`（31 件，dump 本体不入库）各带全字段 `meta.yaml`；`POC-04-scale-h{2,3,4}/`；`facts.tsv`（11 行全 COLLECTED）；`tests/fixtures/INDEX.csv` 的 GD-P10/GD-P11 由 `PLANNED` 改状态；期望表 `tests/golden/memory/`（13 件，含 `synthetic-h0-id{4,8}.expected.yaml` 各 2 298 行） | **达成**：`bash tests/fixtures/scripts/verify.sh`（`--no-index`）**rc=0 / 187 断言全过**；`--index` **rc=0 / 200 断言 / 48 行**（GD-P22/23/24 四维 `[OK]`）；DS-HPROF 分支已接度量名 |
| **0.2** POC-04（`poc/poc-04-hprof`） | 8 个源文件 **3 512 行**；§7.2 十一面 + §7.4 十实验 + §7.5 六条件 + §7.6 四禁令 + §7.3 七臂四维；三臂输入（合成 / JDK 21 真实 / JDK 8 x86_64 真实）；两遍流式扫描 + checkpoint 续跑 | **PASS_WITH_LIMITATIONS（rc=0）**；`cargo test -p poc-04-hprof` 全绿；fmt 与 `clippy --all-targets -D warnings` clean；报告 + 7 份原始件归档（console / console-scale / result.json / census-scale.json / selftest.txt / selftest-console.txt / selftest.json） |
| **0.3** POC-09（`poc/poc-09-objectgraph`） | 11 个源文件 **4 811 行** + `reference/dominator_ref.py` **847 行** + `reference/run-ref.sh`；§12.3 八项算法 + §12.2 九类构造图 + §12.4 三臂对账 + §12.5 五条件 + **16 GiB 资源上界专项**（R-CURVE / R-FIT / R-BIND / R-FILE / B-1~B-3） | **PASS_WITH_LIMITATIONS**（合成臂 rc=0、真实件 rc=2）；`selftest 21/21`；fmt 与 clippy clean；报告 + **20 份**原始件归档（其中 **13 份** `POC-09-ref-*` = 6 组第②臂输出 + 6 组 `/usr/bin/time -l` 计时 + 1 份 run.log） |
| **0.4** 门禁接入 + 合规登记 | `scripts/quality-gate.sh` 四步（§4）；本文件（§2 七条裁定 + §3 偏差） | **达成**（权威门禁轮见 §5.2 末段，随 Stage 0 commit 归档） |

### 5.2 出口门

> Stage 0 出口门（计划原文）：POC-04/09 报告已归档（PASS 或 PASS_WITH_LIMITATIONS，限制逐条披露）+ 上述 7 条裁定已写入 P5 入口文档 + 夹具入库状态**已用 `git ls-files` 复算** → 方可进入 Stage 1。

- **POC-04 / POC-09 报告已归档**：✅ `poc/reports/POC-04-实验报告.md`、`poc/reports/POC-09-实验报告.md`（各按 `JPA-09-004` §22.1 十六段结构 + §22.3 证据要求）；限制在报告 §12（各 8 条）与判定表、JSON 三处同源。
- **七条裁定已书面化**：✅ 本文件 §2。写入 P5 收口清单「已裁定口径」的落盘动作随 Stage 7 新建 `JPA-P5-首轮交付物清单.md` 时接续（本文件是首立处，清单是汇总处）。
- **夹具入库已复算**：✅ `git ls-files` → `tests/fixtures/hprof/` **131 件**（`.hprof` **13 个**）、`tests/golden/memory/` **13 件**；`tests/fixtures/INDEX.csv` 状态词与文件实测一致（改前已 `awk` 复算）。
- **入口条件不成立项已处置**：✅ E1 → D-80（解耦 + 冻结）；E2~E5 达成或按 PASS_WITH_LIMITATIONS 处置。
- **PoC 与产品代码纪律**：✅ Stage 0 未建任何正式产品 crate、未改 `crates/*` 一行；`poc/poc-0{4,9}` 的 `Cargo.toml` 零 `jpa-*` path 依赖（POC-09 只 path 依赖同属第③臂的 `poc-04-hprof`）。

**判定：Stage 0 出口门成立，可进入 Stage 1。** 附带两个硬前置：① Stage 1 必须先让架构守护五处接线就位再写业务码（D-79 触碰 `roster = 21 → 24` 的集合相等断言）；② Stage 4 的资源预算默认值必须按 **153 B/节点** 设置（D-85 / R-46），不得沿用 R-FIT。

**权威门禁轮已落定**：`docs/reports/evidence/20261202T141908Z/`（代码冻结后重跑）。其 `summary.txt` 实测：`01~05` 全 PASS、`06-poc-fmt` / `07-poc-clippy` / `08-poc-test` 全 PASS（作废轮 `20261202T134056Z` 的两项 FAIL 已在本轮被覆盖）、`09~12` PASS、`16/21/21b/22/22b` 为 `PASS(CONDITIONAL)`（rc=2 合法结论）、**`23-poc-04` / `23b-poc-04-selftest` / `24-poc-09` / `24b-poc-09-selftest` 均 `PASS`（rc=0、判定表已产出）**、`14-console-sync` / `15-redact-scan` PASS、`13-baseline` 与 `20-fuzz-smoke` 按设计 SKIPPED；失败步骤 **0**，`结论=PASS`，`证据时效=FRESH`（`src_digest=0584f20944a066a5` 优先于 mtime，O9 纪律）。§1/§4/§5 的数字另按 §6 逐条可复跑，与本不矛盾——门禁轮是汇总证据，§6 是单点复算入口。

## 6. 可复算命令（本文件所有判定的复跑方式）

```bash
# E6 门禁四步的等价手工命令（rc 0 = PASS、rc 2 = CONDITIONAL，两者都算门禁通过）
cargo run --release --offline --manifest-path poc/Cargo.toml -p poc-04-hprof -- run \
  --console poc/reports/data/POC-04-console.txt --json poc/reports/data/POC-04-result.json; echo rc=$?
cargo run --release --offline --manifest-path poc/Cargo.toml -p poc-04-hprof -- selftest; echo rc=$?
./poc/target/release/poc-09-objectgraph run tests/fixtures/hprof/synthetic/synthetic-h0-id8.hprof \
  --synthetic --policy strong --compare-policy \
  --golden tests/golden/memory/synthetic-h0-id8.expected.yaml \
  --ref-script poc/poc-09-objectgraph/reference/dominator_ref.py \
  --census-json poc/reports/data/POC-04-result.json \
  --resource-log poc/reports/data/POC-09-resource-h2h3.txt; echo rc=$?
./poc/target/release/poc-09-objectgraph selftest; echo rc=$?

# 探针串自检（防空跑）：四条都必须输出 ≥1
for s in "── §7.5 通过条件 ──" "§12.3 八项算法 + 三臂对账判定表" "构造图自测表 汇总"; do
  printf '%s -> %s\n' "$s" "$(grep -cF "$s" poc/reports/data/POC-0{4,9}-*.txt | awk -F: '{t+=$2} END{print t}')"
done

# 0.1 数据集自校验（本文件 §5.1 写 187 / 200 两条断言数的出处）
bash tests/fixtures/scripts/verify.sh --no-index; echo rc=$?
bash tests/fixtures/scripts/verify.sh --index; echo rc=$?

# 夹具入库复算（不靠印象）
git ls-files tests/fixtures/hprof | wc -l          # 131
git ls-files | grep -c '\.hprof$'                  # 13
git ls-files tests/golden/memory | wc -l           # 13
sha256sum tests/fixtures/hprof/GD-P10-jdk21-macos-aarch64-small/raw/heap-jdk21-all.hprof

# 两份 PoC 的代码质量（Stage 0 出口门前必须 clean）
cargo fmt --check --manifest-path poc/Cargo.toml
cargo clippy --offline --manifest-path poc/Cargo.toml --workspace --all-targets --all-features -- -D warnings
cargo test  --offline --manifest-path poc/Cargo.toml -p poc-04-hprof -p poc-09-objectgraph

# 资源上界专项（§2 裁定 §4 的 R-BIND / R-FIT 数字出处）
./poc/target/release/poc-09-objectgraph resource \
  tests/fixtures/hprof/POC-04-scale-h2/raw/heap-jdk21-default.hprof \
  tests/fixtures/hprof/POC-04-scale-h3/raw/heap-jdk21-default.hprof \
  > /tmp/poc09-resource-recheck.txt; grep -E 'R-FILE|R-BIND|R-FIT' /tmp/poc09-resource-recheck.txt

# 权威门禁轮（代码冻结后跑，唯一出口证据）
scripts/quality-gate.sh --offline
```
