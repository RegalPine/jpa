# POC-09 实验报告：对象图与支配树验证（含 16 GiB 资源上界专项）

> 依据 `JPA-09-004《技术验证与 PoC 计划》.md` §12 执行，报告结构遵循 §22.1，结论分类遵循 §22.2，证据要求对应 §22.3。
> 算法口径引 `JPA-04-005` §2.1~§2.7（支配关系定义、最短路径按**边序列**计）、§5.4（Lengauer-Tarjan）、§5.5（十步）、§5.6（九个变量）；图与引用强度语义引 `JPA-04-004` §4~§5.3；裁定口径引 P5 计划「关键裁定」§2、§4、§5。判定用语引 `JPA-09-001` §16.5。
> 本报告所有数字均为本机真实运行结果，与 `poc/reports/data/POC-09-*.txt` 同源（console 与 JSON 由同一次 `run()` / `resource()` 产出，不存在两套说法）。
>
> 复跑命令（产物写回 `poc/reports/data/`）：
>
> ```bash
> P=./poc/target/release/poc-09-objectgraph
> R=poc/poc-09-objectgraph/reference/dominator_ref.py
> RL=poc/reports/data/POC-09-resource-h2h3.txt
> # 臂①（真值内生）× 臂②（Python）× 臂③（Rust）三向逐数字对账 —— id8 / id4 各 73 项
> $P run tests/fixtures/hprof/synthetic/synthetic-h0-id8.hprof --synthetic --policy strong --compare-policy \
>   --golden tests/golden/memory/synthetic-h0-id8.expected.yaml --ref-script $R \
>   --census-json poc/reports/data/POC-04-result.json --resource-log $RL \
>   > poc/reports/data/POC-09-h0-id8.txt
> $P run tests/fixtures/hprof/synthetic/synthetic-h0-id4.hprof --synthetic --policy strong --compare-policy \
>   --golden tests/golden/memory/synthetic-h0-id4.expected.yaml --ref-script $R \
>   --census-json poc/reports/data/POC-09-census-h0-id4.txt --resource-log $RL \
>   > poc/reports/data/POC-09-h0-id4.txt
> # 真实 dump（无内生真值 ⇒ P-1/P-2/P-3 只能 CONDITIONAL，这是设计内限制而非缺陷）
> $P run tests/fixtures/hprof/GD-P10-jdk21-macos-aarch64-small/raw/heap-jdk21-all.hprof \
>   --policy strong --compare-policy --ref-script $R \
>   --census-json tests/fixtures/hprof/GD-P10-jdk21-macos-aarch64-small/raw/census-jdk21-all-metrics.txt \
>   --resource-log $RL > poc/reports/data/POC-09-gd-p10.txt
> # §12.2 九类构造图自测（不读夹具，门禁档）
> $P selftest > poc/reports/data/POC-09-selftest.txt
> # 资源上界专项（§12.5 第 4 条 + 裁定 §4）
> $P resource tests/fixtures/hprof/POC-04-scale-h2/raw/heap-jdk21-default.hprof \
>   tests/fixtures/hprof/POC-04-scale-h3/raw/heap-jdk21-default.hprof > poc/reports/data/POC-09-resource-h2h3.txt
> $P resource tests/fixtures/hprof/synthetic/synthetic-h0-id8.hprof --synthetic \
>   > poc/reports/data/POC-09-resource-h0.txt
> ```
>
> 本轮的实质进展不是「支配树写完了」，而是**五个从前自以为正确的前提被自己的实测推翻**：
> 「同源守卫在起作用」是假的（§10.5，守卫里有一条硬编码文件名白名单，比的是 JSON 的文件名，永远不相等 ⇒ 守卫恒真）；
> 「P-4 资源条件通过了」是假的（§10.6，判据读的是一个写死的占位串，KB 级小图也能封「16 GiB 内达到 H2/H3 档」的绿）；
> 「census 边数 = 建图边数」是假的（§10.7，raw = resolved + dangling，GD-P10 上差 595 条）；
> 「R-FIT 给的 16 GiB 上界可用」是假的（§11.4，拟合自变量 `n` 与 `e` 在每点 2 边的构造上完全共线，两个系数不可分辨，且 `cn` 只是 CSR+LT 的解析口径下限 ⇒ 上界乐观 **5.6×**）；
> 还有 P-5 的判定式在 else-if 臂上**恒真**（§10.8），FAIL 分支根本不可达。

## 1. 基本信息

| 项目 | 内容 |
|---|---|
| PoC ID | POC-09 |
| 实验名称 | 对象图与支配树可行性验证（八项算法 + 三臂交叉对账 + 16 GiB 资源上界专项） |
| 规范依据 | JPA-09-004 §12（§12.1 目标 / §12.2 九类构造图 / §12.3 八项算法 / §12.4 六项对照对象 / §12.5 五条通过条件）；算法 JPA-04-005 §2、§5.4~§5.6；图语义 JPA-04-004 §4~§5.3 |
| 执行版本 | git HEAD `0a5cede` + 未提交工作区改动（`poc/poc-09-objectgraph` 为本轮新建，随 Stage 0 收口 commit） |
| 执行时间 | 2026-12-02（本机 UTC 收口） |
| 工程位置 | `poc/poc-09-objectgraph/`：**11 个源文件 4 811 行**（`graph 1 121 / run 780 / cross 839 / facets 485 / dominator 440 / selftest 432 / resource 327 / paths 166 / alloc 116 / main 83 / lib 22`）**+ 第 ② 臂 `reference/dominator_ref.py` 847 行** |
| 测试规模 | `run`（臂①×②×③）：**id8 73/73 PASS、rc=0**；**id4 73/73 PASS、rc=0**；真实件 GD-P10 **48 行 = 35 PASS / 3 CONDITIONAL / 0 FAIL / 10 NOT_\*，rc=2**；`selftest` **21/21 PASS**；`resource` R-CURVE 4 PASS + R-FIT/R-BIND MEASURED + R-FILE 2 PASS + B-1/B-2/B-3 3 PASS，`failed=0 not_run=0`；`cargo fmt --check` 与 `cargo clippy --all-targets -- -D warnings` **均 clean** |
| 依赖纪律 | 零 path 依赖产品 crate（`crates/*`）；允许 path 依赖 `poc-04-hprof`（同属第 ③ 臂的内部分层，先例 POC-10→POC-05）；**真独立性来自第 ② 臂 Python**，不来自 crate 边界；外部依赖仅 `serde`/`serde_json`（workspace 内已有），零新增；全程 `--offline` |
| 数据来源 | Stage 0.1 的 `tests/fixtures/hprof/`（合成件 + GD-P10 真实件 + H2/H3 大档）与 `tests/golden/memory/*.yaml`（各 2 298 行，逐节点 Shallow/Retained/idom/路径） |
| 负责人 | 数据基础设施方向（P5 入口门禁） |
| 结论 | **PASS_WITH_LIMITATIONS**（合成臂退出码 0；真实件退出码 2 = 有 CONDITIONAL，门禁视为通过）。§12.5 五条通过条件在**真值内生臂上 5/5 PASS**；在真实 dump 上 2 PASS / 3 CONDITIONAL（限制来源明确，见 §12）。§12.3 八项算法 **8/8 在合成臂 PASS**、真实件 5/8 PASS + 3 NOT_RUN（无内生真值可比）。限制逐条见 §12 |

## 2. 技术假设

| 编号 | 技术假设 | 验证方式 | 结果 |
|---|---|---|---|
| B1 | Lengauer-Tarjan 可以在对象图上给出与**定义法**（删点后不可达）完全一致的 idom | 合成件按 JPA-04-005 §2.1 另写一套 O(n·m) 定义法，逐节点比对；`selftest` 再对 9 类构造图三向（LT / 定义法 / 手算）比对 | **成立**：E1「第 ① 臂按 §2.1 定义算出的 idom 全量一致」1 行全 PASS；`selftest` 9 类构造图 `ST-LT`/`ST-RET` **18 行全 PASS**（含 4 类环形态） |
| B2 | 环不会让支配分析破裂 | 构造 5 节点纯环 + 根入环，断言「环内互不支配、idom 落在环外」 | **成立**：E2 / SH-2「5 节点 / 环外=true / 入口=5」；`INV`「DFS 每节点仅入一次」`dfs=125 nodes=169`。**没有递归深度上限、没有访问计数截断**这类兜底 |
| B3 | Retained Size 可以只靠支配树子树求和得出 | 超级根 retained == 可达节点 shallow 之和；且逐节点 retained ≥ shallow | **成立**：`INV`「root_retained=4 496 sum_reachable=4 496」；id4 臂 3 976 B（同一张图、只换 identifier 宽度，retained 随字节口径缩放而支配结构不变）；GD-P10 `root_retained=10 757 408 = sum_reachable` |
| B4 | 多父共享点的 retained 归**支配者**而不是平均分 | 构造共享叶子，断言 `retained == shallow` | **成立**：E3 / SH-4「成立=true / 命中 1」；`ST-WEAK3` 进一步断言弱可达路径上的共享叶子 `idom=Some(1) retained=Some(16)` |
| B5 | 不可达对象可以「计入对象数、不计入 retained」 | 合成件内置 44 个不可达点 | **成立**：E4「超级根 retained 4 496 < 全图 shallow 5 896，unreachable=44」；GD-P10 上 `reachable=43 577 / unreachable=28 460 / objects=72 037`，等式闭合 |
| B6 | 最短引用路径按**节点数**计就够了 | 与 golden 的 `hops` 与路径序列逐节点比对 | **不成立（已按 JPA-04-005 §2.6 修正）**：必须按**边序列**计——平行引用边（同 u→v 多次声明）各自成路径，同层不同父要**累加**而非取一。修前 `G-7` 与 `X-NODE 逐节点最短路径条数` 与 golden 不一致；修后 id8 上 `124 个可达点、同层多解 8 个`全等 |
| B7 | 「最短路径条数」可以只报一个布尔（有无多解） | golden 要求逐节点 `shortest_path_count` | **不成立（已修正）**：判据升级为 `G-7 多解声明 124（其中同层多解 8 个）` 与 `X-NODE 逐节点最短路径条数 差异 0` 双条，E9 专门验「不拿任取一条冒充唯一」 |
| B8 | 引用强度可以在建图时「顺手」推断 | `--policy strong` vs `weak-in` 双臂跑同一 dump，比 idom/retained | **成立（且不猜）**：E6 / `ST-WEAK`「policy=0 idom 差异=0 retained 差异=0；图一致=true 支配一致=true」——引用强度**只产证据**（`ST-WEAK2`：strong 臂 0 条、weak-in 臂 1 条，来源 `java/lang/ref/*` 的带出边），可达性策略必须是**显式入参**（裁定 §5），不得默认 |
| B9 | 千万级图在 16 GiB 机器上做支配树需要降级 | `resource` 子命令在真实 H2（98 万）/ H3（1 109 万）档实测累计 high-water | **成立且不需要降级路径**（在 ≤1 109 万节点区间）：H3 档累计峰值 **1 697 351 897 B = 1.58 GiB**、用时 5 395 ms、驻留 435 040→2 443 104 KB；上界由 R-BIND 给出（§11.4） |
| B10 | 递归 DFS 足够（图不会太深） | 用 H4 的链式引用（4 158 万对象）反推 | **不成立（本轮改为全迭代）**：`dominator.rs:22-24` 记录原因——千万级链式引用下递归深度就是栈深度，2 MB 线程栈必然溢出，而且**恰好只在最大的那一档崩**。DFS 与 `compress` 全部迭代化 |
| B11 | `bucket` 用 `Vec<Vec<u32>>` 更直观 | 逐项预算（裁定 §4） | **不成立（本轮改链式平表）**：`Vec<Vec>` 每节点一个 24 B 的 Vec 头，11 094 135 节点 = **2.66 亿字节**只为桶头。改为 `bucket_head + bucket_next`（各 4 B/节点）后桶的总成本 8 B/节点，条目数 = 可达节点数（每节点恰入桶一次） |
| B12 | Python 参考实现能规模化到千万级（充当大图的第二裁判） | `/usr/bin/time -l` 实测第 ② 臂 | **不成立（第 ② 臂只服务小图）**：GD-P10（7.2 万对象）5.77 s / 129 171 456 B；GD-P11（53.5 万对象）**134.00 s / 693 239 808 B**（超 2 GB 外推）。⇒ 真实大档的逐数字交叉不可得，本 PoC 对 H2/H3 只做**聚合级**对账（R-FILE 的 n/e/不可达数与 POC-04 census 一致），逐节点三臂只在合成件与 H0/H1 上闭合（§12 第 3 条） |
| B13 | 「表里全 PASS」等于「判据真的在跑」 | 逐条拆假绿（§10.5~§10.8） | **不成立（本轮抓到并修掉 4 处）**：同源守卫被白名单架空、P-4 读占位串、E7 混用 raw/resolved、P-5 判据在 else-if 臂恒真 ⇒ 全部修复并各自给出**反证实验**（伪造输入后判定确实翻转） |

## 3. 实验目标

1. **算法层（§12.3）**：八项算法逐项实测——对象节点构建 / 引用边构建 / Root Reachability / Immediate Dominator / Dominator Tree / Shallow Size / Retained Size / Reference Path，且 §5.5 十步与 §5.6 九个变量**逐项落地并逐项点名预算**。
2. **交叉层（§12.4 + 裁定 §2）**：三臂对账覆盖六项对照对象（对象数量 / 引用边数量 / Root Reachability / Immediate Dominator / Retained Size / 关键引用路径），任一臂不得冒充另外两臂。
3. **资源层（§12.5 第 4 条 + 裁定 §4，关键路径）**：在 16 GiB 整机 / 8 GiB 分析层预算下实测峰值随**对象数/边数**的增长曲线，给出**可处理上界**；超预算必须走「接受 / 溢写降级 / 拒绝」三态（POC-08 A3 先例）而不是 OOM。**此结论直接决定 Stage 4 `analysis-memory` 的图结构形态**。
4. **诚实性层**：每个 PASS 都必须能被**反证**——给一个错误的输入，判定必须翻转。这是裁定 §2「PoC 判定诚实性优先于门禁绿灯」的延续。

**不作为本 PoC 目标**：内存热点排序 / 泄漏候选 / 类直方图聚合（Stage 5 `hotspot.rs`、`leak.rs`）；产品 crate 改动；HPROF 解析本身（POC-04）；把 Python 臂搬进产品（它只是裁判）。

## 4. 实验环境

| 项目 | 实测值 | 采集方式 |
|---|---|---|
| 主机 | Apple M1（arm64）/ 8 逻辑核 / **16 GB** / macOS 26.7.3 | `uname -m`、`sw_vers` |
| Rust | rustc 1.99.1，`--release --offline` | `rustc --version` |
| 第 ② 臂 | python 3.14.3（`/usr/bin/time -l` 计时与取 `maximum resident set size`） | `POC-09-ref-*.time.txt`（8 份） |
| 分配器口径 | `#[global_allocator] static ALLOC: alloc::Counting`（`alloc.rs`）；**峰值下界 = 计数分配器 high-water**，**驻留上界 = `ps -o rss=`**；**不用 `ru_maxrss` 高水位判定**（POC-07 §12 结论） | `alloc.rs`、`resource.rs` 首部声明 |
| 预算常量 | `BOUND_ANALYSIS = 8 GiB`、`BOUND_MACHINE = 16 GiB`（`resource.rs:39-40`） | 代码位置随证据串给出 |
| 头尺寸口径 | 合成臂 `Headers::synthetic()` = instance/array/class 全 16 B（与生成器 `FIXED_HEADER_BYTES` 一致）；真实臂 `Headers::default()` = **12 / 16 / 12** | run 首行回显 `header=12 class=12 array=16` |
| 图布局 | 节点 `u32` 索引 + CSR（`offsets: Vec<u64>` / `targets: Vec<u32>`）+ 每节点 `shallow_size: u32` | `graph.rs:114` `Graph`；裁定 §4 原样落地 |
| 离线约束 | 全程无网；零新增外部 crate | `--offline` |

## 5. 实验数据

| 数据集 | 规模（节点 / 边 / 可达） | 在本 PoC 中的角色 | 状态 |
|---|---|---|---|
| `synthetic-h0-id8.hprof` | 169 / 198 / 124（unreachable 44） | **主裁判场**：臂①×臂②×臂③ 逐节点全量对账（73 项） | VERIFIED，73/73 PASS |
| `synthetic-h0-id4.hprof` | 169 / 198 / 124，`identifier_size=4` | 宽度臂：验支配结构对字节宽度不敏感（`ref_identifier_size=4` 已回显） | VERIFIED，73/73 PASS |
| `tests/golden/memory/synthetic-h0-id{4,8}.expected.yaml` | 各 2 298 行：168 节点逐点 Shallow/Retained/idom/hops/path 序列 + 9 形状断言 + 12 summary | **臂①内生真值**（生成时即已知，非事后测得） | VERIFIED |
| GD-P10 `heap-jdk21-all.hprof`（真实） | 72 038 / 136 277（raw；resolved 135 682 + dangling 595）/ 43 577（unreachable 28 460） | 真实件闭合：A-1/A-2/A-3/A-5/INV/E4/E5/E6/E7/E10 + 聚合级 ref 对账 | VERIFIED（35 PASS / 3 COND / 10 NOT_\*） |
| GD-P10 `heap-jdk8-all.hprof`（真实，跨 JDK） | 38 090 / 72 968 | 跨 JDK 结构复核（POC-04 侧） | 已在 POC-04 §8 |
| `POC-04-scale-h2/raw/heap-jdk21-default.hprof` | 980 640 / 2 394 486（不可达 1 955） | 资源曲线 R-FILE 第一档 | VERIFIED |
| `POC-04-scale-h3/raw/heap-jdk21-default.hprof` | 11 094 135 / 19 518 386（不可达 1 614） | 资源曲线 R-FILE 第二档（**千万级达成**） | VERIFIED |
| 合成曲线 n=50 000 / 200 000 / 800 000 / 1 600 000（每点 2 边） | 4 档 | R-CURVE 斜率与单调性；R-FIT 拟合输入 | VERIFIED |
| §12.2 九类构造图（单链 / 树 / 多父菱形 / 环 / 根入纯环 / 大数组 / 多根 / 20 层支配层级 / 不可达 / 弱引用） | 3~20 节点，手算期望 | `selftest` 的唯一输入（**不读任何夹具**） | VERIFIED，21/21 |

## 6. 实验方法

1. **三臂分工**（任一臂不得冒充另一臂）：
   - **臂①（内生真值）**：生成器在写字节时就把对象图、支配关系、retained 全部算出并写进 golden YAML；PoC 只读不猜。判据是**逐节点、逐字段**（`G-1`~`G-8`），不是抽样。
   - **臂②（独立实现）**：`reference/dominator_ref.py`（847 行）——**独立编写**的 DFS + 迭代式支配集交集算法（不是 LT 的翻译），另带 `ref_bruteforce_*` 定义法核算；输出 `ref_*` 聚合行 + `ref_node` 逐节点行。Rust 侧 `cross.rs`（839 行）负责解析与双口径比对。
   - **臂③（被测实现）**：Rust `graph.rs` + `dominator.rs`（LT）+ `paths.rs`。
2. **LT 落地按 §5.6 九变量逐项命名**（`dominator.rs:6-16` 的对照表）：`dfs_num / vertex / parent / semi / idom / ancestor / label / bucket / pred`。其中 `bucket` = `bucket_head + bucket_next` 平表、`pred` = CSR（`pred_off: Vec<u64>` + `pred_to: Vec<u32>`）。
3. **对账强度分级**：聚合级（`X-REF` 14 行）< 逐节点级（`X-NODE` 6 行 × 5 字段）< 真值级（`G-*`）。第 ② 臂在大图上退化为「聚合 + 抽样 10 节点」，退化事实由 `第 ② 臂：rc=0 收到 ref_* 行 14 / ref_node 行 10` 明写在日志首行，不伪装成全量。
4. **策略双臂**：`--compare-policy` 让同一次 run 内以 `strong` 与 `weak-in` 各建一次图、各跑一次 LT，断言 `idom`/`retained` 全等（E6）——把「引用强度只标证据不改支配」变成**可执行断言**而不是文档承诺。
5. **资源专项**：`resource` 子命令在**同一进程内**顺序构建 4 档合成图 + 2 档真实大文件，每档记录「本点峰值增量 / 进程累计 high-water / 前后驻留 / 用时 / 不可达数」，再给三态（无预算 / 边预算触发的溢写降级 / 节点预算触发的拒绝）。
6. **反证实验**（裁定 §2 的执行方式）：对每条被判 PASS 的守卫，人为喂一份**错误输入**并确认判定翻转（§10.5~§10.8 各附一次）。

## 7. 实验参数

| 参数 | 值 | 理由 |
|---|---|---|
| `--policy` | `strong`（主臂）/ `weak-in`（对照臂） | 裁定 §5：可达性策略是**显式输入**，HPROF 不标注强弱 |
| `--synthetic` | 合成臂开、真实臂关 | 切换 `Headers::synthetic()`(16/16/16) ↔ `Headers::default()`(12/16/12)；头尺寸直接影响 shallow，混用会让臂间不可比 |
| `--top` | 10 | top-retained 榜单长度（与 POC-04 的类直方图 top-15 分档，用途不同） |
| `--quick` | 关（正式取证）；开（`--quick` 时曲线退化为 20 k/60 k/180 k 三点） | 门禁默认轮不该跑 11 M 档 |
| `max_nodes` / `max_edges` | 0 = 不限；探针档分别取 3 / 8 | B-3 / B-2 用「故意收紧」证明三态可达，而不是证明预算没用 |
| `on_budget` | `Reject`（真实档位）/ `Degrade`（溢写档） | 同一入口三种行为，判据必须覆盖全部三态 |
| 步长序列（合成曲线） | `50_000, 200_000, 800_000, 1_600_000` | 对数间距，能在 16 GB 上跑完又足够拟合斜率；每档 `drop(g)` 后再取下一档，否则峰值单调被上一档撑平（`resource.rs:83-85`） |
| 预算判定式 | `peak_abs_bytes ≤ BOUND_ANALYSIS`（R-FILE） | 用**绝对累计 high-water**而非窗口增量——窗口增量在小档位上必然 0，拿它判「峰值 ≤ 8 GiB」是恒真结论（`resource.rs:26-29`） |
| 退出码 | 0 全通过 / 2 有 CONDITIONAL、NOT_\* / 1 有 FAIL | 与 `run_poc` 判据配套（还要求判定表标题串出现在日志里） |

## 8. 实验结果

### 8.1 §12.3 八项算法（臂① 合成件 id8 的证据串）

| # | 算法 | 实测 | 判定 |
|---|---|---|---|
| A-1 | 对象节点构建 | `nodes=169 objects=168`（唯一 id 数 = 节点数 − 1 超级根）；重复 id 命中 29；悬空根 0 | PASS |
| A-2 | 引用边构建 | 分类之和 = 总边：`instance 87 + array 95 + static 1 + class-link 15 = 198`；悬空 0 | PASS |
| A-3 | Root Reachability | `reachable 124 + unreachable 44 = objects 168` | PASS |
| A-4 | Immediate Dominator | `dfs=125 reachable=125`（含超级根） | PASS |
| A-5 | Dominator Tree | `dom_edges=124 = reachable=124`（每可达点恰一条入边） | PASS |
| A-6 | Shallow Size | 总量 5 896 B；逐节点与臂①一致（`G-1` 168/168） | PASS |
| A-7 | Retained Size | 超级根 4 496 B = 可达 shallow 之和；逐节点（`G-3` 168/168） | PASS |
| A-8 | Reference Path | `hops`（`G-6`）/ 多解（`G-7`）/ 样本路径序列（`G-8`）逐节点一致 | PASS |

真实件 GD-P10 上同一张表：**A-1/A-2/A-3/A-5 PASS，A-4/A-6/A-7/A-8 NOT_RUN**——因为「与第 ① 臂一致」这一判据在真实 dump 上没有第 ① 臂（无内生真值），PoC 选择记 `NOT_RUN` 而不是换成一个更松的判据来凑 PASS。

### 8.2 §12.4 三臂交叉（六项对照对象全覆盖）

| 对照对象（§12.4） | 臂① 真值 | 臂② Python | 臂③ census |
|---|---|---|---|
| 对象数量 | `G-S summary[objects_total] 168` PASS | `ref_object_count 168` PASS | `E7 72 037 / 136 277`（GD-P10）PASS |
| 引用边数量 | `summary[reference_edges] 198` PASS | `ref_reference_edge_count 198` PASS | raw 口径 + 拆解 `= 建图 135 682 + 悬空 595` PASS |
| Root Reachability | `summary[reachable_objects] 124` + `[unreachable_objects] 44` PASS | `ref_reachable_object_count 124` + `ref_unreachable_object_count 44` PASS | `A-3` 等式闭合 PASS |
| Immediate Dominator | `G-2` 168/168 PASS | `X-NODE 逐节点 idom` 差异 0 PASS | `INV idom 构成树`（43 577 全挂上）PASS |
| Retained Size | `G-3` 168/168 + `summary[retained_bytes_super_root] 4 496` PASS | `ref_total_retained_bytes 4 496` + 逐节点差异 0 PASS | `INV root_retained = sum_reachable` PASS |
| 关键引用路径 | `G-6 hops` / `G-7 多解 124（同层多解 8）` / `G-8 样本序列 124` 全 PASS | `X-NODE hops（含 null 语义）`、`逐节点最短路径条数` 差异 0 PASS | `A-8` PASS |
| （额外）不变量 | `ref_invariants_ok 1`、`ref_bruteforce_mismatches 0`（125 节点定义法核算） | 同左 | `INV` 3 行 PASS |

`X-POLICY` 行专门验「第 ② 臂回显的 policy 与本臂一致」（`strong` = `strong`）——防止第 ② 臂悄悄用另一套可达性语义而无人察觉。

### 8.3 §12.2 九类构造图（`selftest`，不读夹具）

21 行全 PASS：`ST-LT`/`ST-RET` 各 7 行（单链 4 / 树 6 / 多父菱形 4 / 环 3 / 根入纯环 3 / 大数组 3 / 多根 3 节点，LT 与定义法与手算三方一致）、`ST-DEPTH 20 层链 retained 阶梯 320`、`ST-DEPTH2 尾点 idom=19`、`ST-UNREACH`（`reachable=false idom=None hops=None retained=999`）、`ST-UNREACH2`（3 可达 + 1 不可达 = 4）、`ST-WEAK`/`ST-WEAK2`/`ST-WEAK3`。

### 8.4 §12.5 五条通过条件

| # | 条件 | 合成件（臂①存在） | GD-P10 真实件 |
|---|---|---|---|
| P-1 | 算法结果与已知测试图一致 | **PASS**（golden 25 行全 PASS / selftest 0 失败） | CONDITIONAL（golden 缺位，`PASS 0/1 未测 1`，selftest 0 失败） |
| P-2 | Retained Size 计算正确 | **PASS**（逐节点①+ 聚合②+ 逐节点② 三证齐全） | CONDITIONAL（golden=NOT_RUN，两证来自②） |
| P-3 | 循环引用不导致无限遍历 | **PASS**（环内无支配点 + `dfs_invariant=true`） | CONDITIONAL（真实 dump 无环夹具，`dfs_invariant=true` 仍成立） |
| P-4 | 大图处理符合资源预算 | **PASS**（读 `resource` 原始件的真实凭据：`R-FILE 全 PASS：最大 n=11 094 134，累计峰值 1 697 351 897 B ≤ 16 GiB；上界见 R-BIND（保守口径），R-FIT 只是解析口径下限`） | PASS（同源） |
| P-5 | 无法解析的对象不会静默丢弃 | **PASS**（`unresolved=0 dangling_edges=0 malformed=0 unknown_sub=0` 留痕=true） | **PASS**（`dangling_edges=595 notes=2 留痕=true`——**有悬空也必须留痕**才算过） |

### 8.5 top-retained（合成件 id8，rank,retained,shallow,id）

`1,1800,32,0x11a8` / `2,1768,40,0x11b0` / `3,576,32,0x12c8` / `6,544,40,0x12d0` / `10,416,416,0x1438` —— 榜首 retained/shallow = 56.3×，榜尾 = 1.0×（叶子），符合「retained ≥ shallow」且分布合理；`E5 Retained top-N 单调`（子 ≤ 父）在 GD-P10 的 43 577 个可达点上亦成立。

## 9. 性能数据

| 档 | 节点 | 边（raw） | LT 用时 | 说明 |
|---|---|---|---|---|
| 合成 id8 / id4 | 169 | 198 | 0 ms | 全量三臂对账的总用时以 golden/ref 为主 |
| GD-P10 真实件 | 72 038 | 136 277 | **4 ms** | 建图 135 682 resolved + 595 悬空；第 ② 臂 Python 同档 **5.77 s** ⇒ Rust 臂 ≈ **1 400×** |
| H2 真实件 | 980 640 | 2 394 486 | **406 ms**（含解析） | 累计峰值 0.22 GiB |
| H3 真实件 | 11 094 135 | 19 518 386 | **5 395 ms**（含解析） | 累计峰值 1.58 GiB |
| 合成 1 600 000 | 1 600 000 | 3 199 997 | **479 ms** | 每点 2 边的最坏链式形状 |
| 第 ② 臂（Python）参考 | 534 635（H1） | — | **134.00 s / 693 239 808 B** | 已逼近可用极限 ⇒ 第 ② 臂不承担大档 |

结论：**LT 的算法成本不是瓶颈**（11 M 节点全链路 5.4 s），瓶颈是内存驻留（§11）；`analysis-memory` 的实现重心应放在**紧凑布局与流式建图**，而不是支配算法本身的渐进优化。

## 10. 正确性验证

1. **逐节点全等而非聚合近似**：`G-1`~`G-8` 八项各 168 行逐点比对（含 `hops=None` 这类哨兵语义），`X-NODE` 六项 ×5 字段全等 ⇒ 支配树、retained、路径三套结果都是**结构级**一致，不是总量对得上。
2. **定义法兜底**：`ref_bruteforce_nodes=125 / ref_bruteforce_mismatches=0`——第 ② 臂对全部 125 个 DFS 可达点跑了一遍「删点后不可达」的暴力定义法，与 LT 结果零差异（E1 的第 ② 臂侧独立佐证）。
3. **宽度不变性**：id8 与 id4 两张图的 `nodes/edges/reachable/idom/retained 结构` 完全相同，只有字节口径随宽度缩放（id8 `shallow 5 896 / retained 4 496` vs id4 `shallow 5 160 / retained 3 976`）⇒ 支配分析对 `identifier_size` 不敏感，符合预期（若敏感即说明宽度泄漏进了结构层）。另需记一笔：POC-04 在同一份合成件上报的是 `shallow_payload`（只算对象/数组的**数据字节**，不含对象头，`experiments.rs:135`）= 3 156 / 2 112 B，本臂报的是 `shallow_bytes_total`（含 16 B 定长头，与生成器真值同口径）= 5 896 / 5 160 B。把本臂换算成 payload-only（`5 896 − 168×16 = 3 208 B`）后与 POC-04 的 3 156 B 仍差 **52 B**，本轮**未把这 52 B 溯源**（header / 对齐口径不同是最可能的来源）⇒ 记作「两臂 shallow 口径尚未统一」（§12 第 5 条），而不是当作已对账。
4. **真实件上的悬空引用闭环**：GD-P10 有 **595 条悬空引用边**（指向 dump 内不存在的 objId，另有 2 条 root 记录悬空）。PoC 的处理是「计入 raw 口径 + 单独计数 + 建图时丢弃但留痕」，`P-5` 因 `notes=2 留痕=true` 判 PASS——**如果实现把 595 静默丢掉，这一行就是 FAIL**（§10.8 的恒真修复保证了这一点）。
5. **守卫反证（发现⑫）**：`census_metrics` 的同源校验原本写作 `!f.ends_with("synthetic-h0-id8.hprof") || 文件名不等`，两个条件叠加使守卫**恒真**。改为 `Path::new(f).file_name() != dump.file_name()` 后做反证：把 id4 的 census 塞给 id8 的 run ⇒ E7 从 `PASS` 翻成 `NOT_RUN`。**教训：守卫自己也要有负例测试。**
6. **P-4 反证（发现⑬）**：原判据 `if budget.contains("拒绝") … else if budget.is_empty() … else { PASS }`，而调用方传的是写死串 `"见 resource 子命令"` ⇒ 任何 dump（哪怕是 KB 级）都能封「16 GiB 内达到 H2/H3 档」的绿。修法：新增 `--resource-log`，解析其中 `R-FILE` 行的 verdict 与峰值，五级判定（全 PASS / 峰值超 16 GiB → FAIL / 未达千万级 → CONDITIONAL / 缺日志 → NOT_RUN）。反证：删掉 `--resource-log` 后 P-4 立刻变 `NOT_RUN`。
7. **边数口径（发现⑭）**：见 §11.3 与 POC-04 §10 第 3 条。修后 `E7` 在 GD-P10 上从 FAIL 转 PASS，且证据串**把差额显式写出来**（`= 建图 135 682 + 悬空 595`），不再用两个不同含义的数互比。
8. **P-5 恒真（本轮新发现）**：`conditions5` 里 `if silent == 0 { PASS } else if noted || silent > 0 { PASS } else { FAIL }`——第二个臂的 `silent > 0` 在该分支恒真 ⇒ **FAIL 永不可达**。改为 `if silent == 0 || noted { PASS } else { FAIL }`，即「要么真的没有静默丢弃，要么必须有留痕」；`notes=0 且留痕=false` 时才会 FAIL。

## 11. 资源消耗

### 11.1 合成曲线（同形状：每点 2 边）

| 档 | 峰值窗口增量 | 累计 high-water | 驻留 before→after | 用时 |
|---|---|---|---|---|
| n=50 000 | 7 390 212 B | 7 391 983 B | 1 696→9 952 KB | 21 ms |
| n=200 000 | 22 171 488 B | 29 563 471 B | 9 968→43 216 KB | 49 ms |
| n=800 000 | 88 684 416 B | 118 247 887 B | 43 216→186 000 KB | 208 ms |
| n=1 600 000 | 118 245 888 B | 236 493 775 B | 186 000→388 288 KB | 479 ms |

### 11.2 真实档位

| 档 | 本点峰值增量 | 累计 high-water | 驻留 before→after | 用时 | 判定 |
|---|---|---|---|---|---|
| H2（980 639 对象） | 0 B（被前序档撑住，故看绝对值） | **236 493 775 B = 0.22 GiB** | 388 336→435 024 KB | 406 ms | PASS |
| H3（11 094 134 对象） | **1 460 858 122 B** | **1 697 351 897 B = 1.58 GiB** | 435 040→2 443 104 KB | 5 395 ms | PASS |

### 11.3 §5.6 九变量逐项预算（裁定 §4 要求逐项点名，公式取自 `dominator.rs:54-74`）

| 变量 | 每元素 | H3（n=11 094 135，dfs=11 094 135，e=19 518 386） | GD-P10（n=72 038，e=135 682） |
|---|---|---|---|
| `dfs_num` | 4 B/节点 | 44 376 540 | 288 152 |
| `parent` | 4 B/节点 | 44 376 540 | 288 152 |
| `idom` | 4 B/节点 | 44 376 540 | 288 152 |
| `ancestor` | 4 B/节点 | 44 376 540 | 288 152 |
| `label` | 4 B/节点 | 44 376 540 | 288 152 |
| `bucket_head` | 4 B/节点 | 44 376 540 | 288 152 |
| `bucket_next` | 4 B/节点 | 44 376 540 | 288 152 |
| `vertex` | 4 B/DFS 序号 | 44 376 540 | 174 312 |
| `semi` | 4 B/DFS 序号 | 44 376 540 | 174 312 |
| `pred`（CSR） | 8 B/节点 + 4 B/边 | 88 753 088 + 19 518 386 | 576 312 + 135 682 |
| 另：`reachable` 1 B/节点、`retained` 8 B/节点、`dom_children` 12 B/节点 + 8 B/节点 off | — | 11 094 135 + 44 376 540 + 88 753 088 + 11 092 993 | 72 038 + 288 152 + 576 312 + 43 577 |
| **LT + CSR 合计** | — | **662 977 090 B = 0.617 GiB（59.8 B/节点）** | **4 057 761 B（56.3 B/节点）** |

`bucket` 若按 `Vec<Vec<u32>>` 实现，H3 档仅桶头就要 **266 259 240 B（= 0.248 GiB 的额外驻留）**，是本轮改用链式平表的直接理由。

### 11.4 上界（两条口径，取保守者）

| 口径 | 每节点成本 | 8 GiB | 16 GiB |
|---|---|---|---|
| R-FIT（最小二乘，合成曲线，解析口径**下限**） | 节点 ≈27.4 B / 边 ≈41.1 B | ≈313 821 243 节点 | ≈627 642 486 节点 |
| **R-BIND（真实档位实测，保守）** | **153.0 B/节点**（本点增量口径 131.7 B/节点） | **≈56 145 037 节点** | **≈112 290 074 节点 ≈ 1.98 亿边** |

**R-FIT 的 627 M 不可用作产品上界**（新发现，见 §12 第 4 条）：① 合成曲线每点都是 2 边，`n` 与 `e` 完全共线 ⇒ 最小二乘的两个系数在数学上**不可分辨**；② `cn` 只覆盖 CSR+LT 的解析口径下限，不含 `objId → 索引` 映射、shallow 表、类名/UTF8 表、解析暂存；③ 用 H3 实测回代得 153.0 B/节点，比 27.4 B 高 **5.6×**。因此 POC-09 对外承诺的上界是 **16 GiB ≈ 1.12 亿对象 / ≈1.98 亿引用边**（保守口径，含全部实测开销）。

### 11.5 超预算三态（POC-08 A3 先例）

| 态 | 实测 | 判定 |
|---|---|---|
| B-1 接受（无预算） | `nodes=980 640 edges=2 394 486 peak=1 697 351 897 B` | PASS |
| B-2 溢写/降级（边预算 = 8） | 部分交付 `edges=3` + `degraded=1` + `notes=1`（H2 档；合成 h0 档因边不足只留 8 条并记 `notes=19`） | PASS |
| B-3 拒绝（节点预算 = 3） | `Budget` 错误：`节点 已用 1 015 / 上限 3` | PASS |

## 12. 已知限制

1. **真实大 dump 没有内生真值**（设计内限制，非缺陷）：GD-P10 及更大档位上 P-1/P-2/P-3 只能 CONDITIONAL、A-4/A-6/A-7/A-8 只能 NOT_RUN。逐节点三臂闭合**只在合成件上成立**。真实件的信心来自「同一份 dump 上 Rust 建图 / Python census / facts.tsv 三方聚合数字全等」+「合成件上算法已被逐点证明」。
2. **无 MAT / jhat**（裁定 §2 已预告）：第 ② 臂只能是自己写的 847 行 Python，独立性是「跨语言 + 跨算法」而非「跨厂商」。这条同时是 POC-04 §12 第 2 条的镜像，登记为 P5 偏差。
3. **第 ② 臂在大档退化**：Python 臂在 H1（53.5 万对象）已需 134 s / 661 MiB，无法覆盖 H2/H3。⇒ GD-P10 的 `ref_node` 只回 10 个抽样节点，H2/H3 无逐节点交叉。**这是上界测算只依据 Rust 实测、不依据「两臂一致」的原因。**
4. **R-FIT 的上界乐观 5.6×**（本轮新发现并已修正）：见 §11.4。修正方式不是删掉 R-FIT，而是**再加一条保守口径 R-BIND 并让 P-4 的证据串指向它**——两条都留在日志里，读者能看到差异而不是被单一数字安抚。
5. **`Headers` 是外部输入，不是解析结果**：真实件用 12/16/12、合成件用 16/16/16。Retained 的绝对字节数依赖这组口径，因此**跨 dump 比较 retained 必须同时比较 header 口径**（Stage 2 的 `SizeAccounting` 枚举即为此设）。另外两臂的 shallow **尚未对齐到同一个定义**：POC-04 报 payload-only、本臂报含头总量，换算后仍差 52 B 未溯源 ⇒ Stage 3 必须先用一个共享的 `SizeAccounting` 定义把两侧口径统一到同一个可复算公式，否则直方图字节数与 retained 会两套说法。
6. **弱引用证据只覆盖 `java.lang.ref.*`**：`ST-WEAK2` 在合成件上 weak-in 臂只得出 1 条边证据；真实 dump 中的 `ClassLoaderData`、JNI global、finalizer 队列等 JDK 内部弱语义结构未被识别为证据项（HPROF 本身不标注）。⇒ 裁定 §5「只标证据不猜语义」在产品侧必须允许「证据不全」这一状态，不能给「已完整识别弱引用」的印象。
7. **`dangling` 595 条的成因未溯源**：已知是 dump 内 objId 缺失（可能与 `-all` 模式下的对象剔除有关），但本 PoC 只做「计数 + 留痕」，不做修复或猜测。Stage 3 需在产品侧保留该计数并可解释。
8. **单轮采样、机器有并发负载**：用时与驻留数字为单轮实测（±20%），不作为性能基线；正式基线走 `scripts/baseline.sh`（Stage 7）。

## 13. 风险分析

| 风险 | 影响 | 概率 | 缓解 |
|---|---|---|---|
| 产品侧沿用 R-FIT 口径报上界 | 用户在 2 亿对象档 OOM，而文档说「6 亿可容」 | **高（若不落实）** | R-BIND 已进日志与本报告；Stage 4 的实现要求把预算常量按 **153 B/节点** 设默认，并在 CLI 输出保守/乐观两值 |
| 千万级图 + 落库双份驻留（图 + entity_store） | 峰值叠加超预算 | 中 | 裁定 §4「分析层不得持有 domain 对象全量」；Stage 3/4 采用「建图即落库、图只留索引」的流水形态，并用本 PoC 的 R-CURVE 斜率做预算回归 |
| 最短路径的多解语义被产品简化成「任取一条」 | 与 golden 不一致、用户误判唯一路径 | 中 | `G-7`/`G-8`/`E9` 三条判据 + `X-NODE 逐节点最短路径条数` 已进门禁步骤 24；Stage 4 的 `paths.rs` 必须保留 `path_count` 字段 |
| `--policy` 默认值在产品里被隐式化 | 违反裁定 §5，弱引用堆的 retained 会被高估/低估 | 中 | 本 PoC 的 E6 证明「两种策略结果相同」仅限该夹具；产品侧必须**必填** `ReachabilityPolicy`（Stage 2 建模为入参而非默认值） |
| 第 ② 臂无法覆盖大档 → 大图结论只有单臂 | 交叉验证强度下降 | 中 | 以 POC-04 census（跨语言 python）+ facts.tsv 作为聚合级双臂替代；Stage 7 的验收把大档判据限定为**聚合级**并写明 |
| `Vec<Vec>` 桶、递归 DFS 这类「更直观实现」在产品里回潮 | 大档直接崩 | 低 | 理由已写进 `dominator.rs:18-24` 文档注释，并在 Stage 4 的评审清单里列为「结构性禁令」 |
| 门禁只跑 id8 一臂 | id4（宽度）与 GD-P10（真实件）回归丢失 | 中 | 步骤 24 目前跑 id8；P5 收口清单需登记「宽度臂与真实件臂为手工档」，或后续扩为三步（Stage 7 决定） |

## 14. 备选方案

| 方案 | 为何不采 |
|---|---|
| 朴素迭代交集算法求 idom（而非 LT） | 实现更短，但 O(n·m) 在 11 M 节点 / 19 M 边上是 2×10¹⁴ 次操作，绝对不可行；本 PoC 把它留作**第 ② 臂与定义法核算**，正是它的价值所在 |
| `Vec<Vec<u32>>` 作 bucket | §11.3：H3 档仅桶头 2.48 亿字节，且 n 次 Vec 分配会让峰值锯齿恶化 |
| 递归 DFS / 递归 `compress` | 千万级链式引用必然栈溢出（B10），且只在最大档崩 ⇒ 全部迭代化 |
| 用 `HashMap<ObjId, Node>` 常驻对象图 | 每节点额外 ~48 B 的哈希开销（11 M 节点 = 528 MB），且 `ObjId` 是 u64、索引是 u32；现方案用一次性排序 + 二分建索引，图内只留 `u32` |
| 拿 `ru_maxrss` 判峰值 | POC-07 §12 已证其在 macOS 上是进程生命周期高水位、含前序负载，会得出「峰值永远不变」的假结论 ⇒ 用计数分配器 high-water + `ps rss` 双口径 |
| 大图上也让 Python 跑逐节点 | 134 s / 661 MiB 已是 H1；H3 需数小时且先 OOM。诚实记「聚合级对账 + 抽样」优于「伪造全量交叉」 |
| 把 retained 存成 `u32` | 单个子树 retained 可超过 4 GiB（H4 的 2.16 GB 堆已接近），必须 `u64`；这是 §11.3 里 `retained 8 B/节点` 的原因 |
| 引用强度在建图时按类名/字段名推断 | 违反裁定 §5 与 P4 §8.4 纪律；E6 的「策略双臂同果」证明**不作为默认**也能工作 |

## 15. 结论

**PASS_WITH_LIMITATIONS**。

- §12.3 八项算法：合成件 **8/8 PASS**；真实件 5 PASS + 3 NOT_RUN（无内生真值，设计内限制）。
- §12.4 六项对照对象：**全覆盖且三臂同表**；`X-REF` 14 行、`X-NODE` 6 行 ×5 字段、`G-*` 20 行，id8/id4 各 **73/73 PASS（rc=0）**；GD-P10 **48 行 = 35 PASS / 3 CONDITIONAL / 0 FAIL / 10 NOT_\*（rc=2）**。
- §12.2 九类构造图：`selftest` **21/21 PASS**。
- §12.5 五条通过条件：合成件 **5/5 PASS**；真实件 2 PASS / 3 CONDITIONAL，且 **P-4 的 PASS 建立在实测 `resource` 原始件之上**（占位串封绿已废除）。
- 资源上界（裁定 §4）：**16 GiB ≈ 1.12 亿对象 / ≈1.98 亿引用边**（保守口径），11 094 135 对象 / 19 518 386 边的真实 dump 全链路 **5.4 s / 1.58 GiB**，无需降级；超预算三态全部实测可达。
- 限制 8 条（§12），其中**必须进 P5 入口文档**的是第 1、2、3、4 条；第 4 条（R-FIT 乐观 5.6×）为本轮新发现，已登记为技术风险 **R-46** 并在 §13 给出产品侧强制口径。
- **本 PoC 的结论足以支撑 Stage 4/5 的实现形态决策**：CSR + `u32` 索引 + 迭代 LT + 平表 bucket + 预算三态，不需要引入外部图算法库，也不需要分阶段持久化对象图。

## 16. 架构决策建议

1. **`analysis-memory` 的图就用本 PoC 验证过的布局**：`offsets: Vec<u64>` + `targets: Vec<u32>` + `shallow_size: Vec<u32>` + `retained: Vec<u64>`，节点身份是 `u32` 索引、对象 id 只在边界出现。裁定 §4 从「约束」升级为「已实测方案」，预算默认值取 **153 B/节点**（保守）而非 CSR+LT 的 59.8 B/节点。
2. **支配树一次成树、多消费者复用**：retained / top-N / 引用路径 / 泄漏候选都只读同一棵 `dom_children` 树，禁止各自重跑 LT；Stage 5 的 `hotspot.rs`、`leak.rs` 消费 `Analysis` 而非重建。
3. **`shortest_path_count` 与路径序列是**必须建模**的字段**：JPA-04-005 §2.6 的「按边序列计」不是可选精度，而是本 PoC 里唯一被 golden 逐点钉住的语义；`domain` 侧 `ObjectPath` 要带 `is_ambiguous`/`path_count`（Stage 2）。
4. **引用边三口径同时落库**（raw / resolved / dangling）+ 结构级不变量 `raw = resolved + dangling`：与 POC-04 §16 第 2 条同源，本轮的 E7 假 FAIL 是它的代价证明。
5. **可达性策略是入口参数，不是常量**：`ReachabilityPolicy` 必须由调用方显式给出（CLI 有默认值也要显式回显），弱引用证据集允许「不完整」状态。
6. **预算三态是产品契约的一部分**：`接受 / 降级(部分交付 + degraded + notes) / 拒绝(Budget 错误 + 已用量/上限)` 三态在 Stage 4 的 `GraphError` 与 CLI 退出码里都要有对应，且降级时必须能回答「为什么少了 595 条边」。
7. **门禁与后续轮次**：`quality-gate` 步骤 24/24b 的判据 = `rc ∈ {0,2}` **且**判定表标题串（`§12.3 八项算法 + 三臂对账判定表` / `构造图自测表 汇总`）必须在日志出现；探针串已逐一 `grep -qF` 命中归档日志。宽度臂（id4）与真实件臂（GD-P10）当前为**手工取证档**，P5 收口清单需登记该缺口或扩步。
