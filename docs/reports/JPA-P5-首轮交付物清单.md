# JPA-P5 首轮交付物清单（内存与 GC 深度分析 / 库能力全交付，版本停在 0.5.0）

依据 `JPA-09-005` §4.6（P5 目标 / 出口条件）与计划 `JPA_P5_内存与GC深度分析`（M5 / 目标 1.2.0）；工作包定义 `JPA-09-002` §10（`JPA-WP-P5-001~011`）；证据闸门 `JPA-09-002` §16.2 / §16.3。入口判定与七条关键裁定住在 `docs/reports/JPA-P5-入口门禁判定与合规偏差.md`（下称**入口文档**，偏差 **D-79~D-88** / 纪律偏差 **PD-15~PD-18** / 风险 **R-46~R-52** 已在彼登记），本文件是 **P5 首轮的出口证据与易变数唯一权威**；新偏差自 **D-89** 起、纪律偏差自 **PD-19** 起、新风险自 **R-53** 起（R-53~R-55 已同步登记 `JPA-P0-技术风险登记表.md`）。

## 0. 已裁定口径

| # | 口径 | 内容 |
|---|---|---|
| O1 | **本轮边界** | 交付 P5 的**库能力全链**：HPROF 解析（结构 / 记录 / 流式 / 存储模型）+ 对象图（构建 / 路径）+ 支配树 / 热点 / 泄漏候选 + GC 指标 / 效率 / 差分 + CLI 出口 + 报告 + Fuzz 第 5 目标；**产品可见性侧冻结**：不翻 `nav.rs` 的内存 / GC 页、不 bump 版本（裁定 6 ⇒ D-61 口径 / R-55） |
| O2 | **版本口径（⇒ §1.1）** | `Cargo.toml:13` 保持 **`0.5.0`**；不宣布 1.0.0、不 bump 1.2.0。理由与解锁条件在 §1.1（计划 §7.5 要求的显式裁定落盘处） |
| O3 | **crate 粒度** | 新建 `parser-hprof` / `analysis-memory` / `analysis-gc` 三 crate（workspace 21 → **24**）；**不建 `analysis-core`**（裁定 7：共享契约一律落 domain）——偏离 §4.6 字面处已按裁定 1 登记 **D-79** |
| O4 | **零新增外部依赖** | 本轮 staged `Cargo.lock` diff 仅 **+2 行**（`"jpa-analysis-gc"` / `"jpa-analysis-memory"` 两条依赖引用，随 Stage 7.1 application 接线），三个新包自身的 Cargo.lock 条目已在 Stage 4~6 commit 入库；**外部包新增 0 个**，`--offline` 全程成立 |
| O5 | **PoC 判定诚实性** | POC-04 / POC-09 判 **PASS**（含 `23b` / `24b` selftest 两道防空跑自证）；POC-05 / POC-10 维持 **CONDITIONAL** 沿用判定（门禁计通过不写成 PASS）；三臂替代「成熟 Heap Analyzer」（裁定 2：内生真值 / Python 独立实现 / `jcmd GC.class_histogram` 活体）**无 MAT/jhat 是环境事实不是降级** |
| O6 | **并行度** | 分析出口**单线程确定序**（P4 O6 / D-57 沿用）；「并行分片 1/2/4/8 worker 不重不漏」断言面未落地 ⇒ **D-90** |
| O7 | **domain 是唯一语义真相** | 差分一律消费 `profile.rs:1865` 的 `ComparabilityVerdict` + `ComparisonDimension`（加性扩枚举、基数登记），**不新建第二个 verdict 类型**；泄漏候选走 `domain::finding` 载体；启发式全部在 `analysis-memory/src/leak.rs`（domain 硬约束 1 不破） |
| O8 | **提交授权** | 本轮收尾执行**单一 commit**（Stage 7.1+7.2+7.4 全部变更一次提交，含本清单与全部证据）；门禁轮时刻的工作树构成见 §1「Git 状态」行 |
| O9 | **文档纪律** | 易变数唯一权威在本文件 §1/§1.1；证据覆盖当前代码以 **`src_digest` 内容哈希优先于 mtime**——本轮两轮作废后修复 fmt/clippy 再跑权威轮，`src_digest=95186937c8d20998` 即权威轮实测的交付态 |
| O10 | **环境前提** | macOS arm64 单机、无网、无 MAT/jhat；JDK 21.0.13.1 arm64 + JDK 1.8.0_202 x86_64（GD-P10 双臂为 Stage 0 **固定采集件**，本轮未重采）；因此兼容性结论只在单机双 JDK 成立（⇒ **D-89**） |

## 1. 交付基线（易变数唯一权威）

| 项 | 值 | 证据 |
|---|---|---|
| **唯一权威门禁轮** | `docs/reports/evidence/20261203T013941Z/`：`scripts/quality-gate.sh --offline --fuzz`，**28 步 = 23 PASS + 4 PASS(CONDITIONAL) + 1 SKIPPED**（步名全集 `01..12` / `13-baseline` / `14` / `15` / `16..20` / `21` / `21b` / `22` / `22b` / `23-poc-04` / `23b` / `24-poc-09` / `24b`；复算式 `grep -cE '^[0-9]{2}[a-z]?-[a-z0-9-]+=(PASS\|SKIPPED)' summary.txt` → **28**；`13-baseline` 需显式 `--baseline` 沿用 P4 口径；**23/23b/24/24b 判定表标题均出现在日志**且 rc=0）；`20-fuzz-smoke=PASS`（**五目标**）；`15-redact-scan=PASS`；时效三行 `latest_code_mtime=1796261302` / `archive_started=1796261981` / `src_digest=95186937c8d20998` → **`证据时效=FRESH`、`结论=PASS`** | 该轮 `summary.txt` + `index.md` |
| 门禁轮的 Git 状态 | HEAD = **`3327fc06830298339a36a2add81bba707be553c3`**（main，Stage 4~6+7.3），门禁轮时刻**工作树状态 = 86 个未提交变更**（Stage 7.1/7.2 + fuzz 崩溃闭环 + 本清单系文档，⇒ O8 收尾单 commit） | `summary.txt`「工作树状态」行 |
| 工具链 | rustc **1.99.1** (58cf8f9c3 2026-10-13) / cargo 1.99.1 / clippy 0.1.99，全程 `--offline` | 同轮 `summary.txt` 头部 |
| **测试总量（交付态）** | 主 workspace **1 991 passed / 104 个测试目标 / 5 ignored / 0 failed**；poc workspace **440 passed / 36 个测试目标 / 5 ignored / 0 failed**。按 §1.2 固定四式从同轮 `04-test.log` / `08-poc-test.log` 算出 | 同轮两份日志 |
| workspace 成员 | **24 个 crate**（P4 的 21 + `parser-hprof` / `analysis-memory` / `analysis-gc`）；`Cargo.lock` 里 **24 个 `jpa-*` 包全部 `0.5.0`**（无半 bump） | `summary.txt`「主 workspace」行；`Cargo.lock` 逐 `[[package]]` 校验 |
| poc 成员 | **12 个**（P4 的 10 + **`poc-04-hprof`** / **`poc-09-objectgraph`**） | `summary.txt`「poc 成员」行、`poc/Cargo.toml` |
| **体积（可复算）** | `git diff --numstat -M 0a5cede -- crates fuzz` 的 `.rs` 新增 **21 891 行**（`*/src/*` **19 658**、`*/tests/*` **2 214**；P4 基线 `0a5cede` = P5 全轮起点） | 上述 `git diff --numstat` 一条命令 |
| 夹具与 golden | `tests/fixtures/INDEX.csv` **52 → 55 行**（+5/−2：GD-P10 双臂状态转 `COLLECTED` + POC-04-scale h2/h3/h4 三档入账 `GD-P22~24`）；`tests/fixtures/hprof/` 六目录（synthetic 正例 id4/id8 + **malformed-* 十项** + GD-P10-small 真实双臂 + POC-04-scale 三档）；**git 跟踪夹具 326 文件 / 44 MB**，`raw/*.hprof` 大件按裁定 3 不入库（磁盘 3.2 G 由 `collect-hprof.sh` 可重建）；golden `tests/golden/memory/*.yaml` **13 份 / 6 665 行**（GD-P10×4 / GD-P11×4 / POC-04-scale×3 / synthetic-h0×2） | `INDEX.csv`；`git ls-files tests/fixtures \| wc -l` |
| 夹具自校验 | `bash tests/fixtures/scripts/verify.sh --index` 与全量断言 rc 0（入口文档 §Stage 0.1 实测沿用） | 入口文档 §4 |
| **fuzz 基线** | **五目标**（新增 `parse_hprof`）各实跑 131~146 s：exec **1 330 / 3 793 / 13 509 / 79 531**（jfr / gc_log / profile / hprof）+ `parse_thread_dump` **rc=1 真实崩溃 1 次**；加长轮 `parse_hprof` **301 s / 193 687 runs / cov 2 830→2 898**（`-seed=20261203`）；受控注入反证 rc=1 + deadly signal + 现场 31 B + 回滚 diff=0；语料 96 → **97 条 / 2 030 583 B** | `docs/reports/fuzz/P5-Fuzz-基线.md` §0/§4/§5/§6/§7；会话 `fuzz/sessions/20261203-091211-p5-baseline/` |
| 磁盘读数（定稿实测） | 数据卷 **228 GiB 总 / 162 已用 / 42 可用（80%）**；`tests/fixtures` 磁盘 **3.2 G**（git 跟踪 44 MB，差异即裁定 3 的不入库大件） | `df -g .`；`du -sh tests/fixtures` |

### 1.1 版本口径裁定（计划 §7.5 要求的落盘处；本节是「P5 对外是什么版本」的唯一出处）

**裁定：本轮不 bump、不宣布。`[workspace.package] version` 保持 `0.5.0`，`Cargo.toml:13` 即证据。导航不翻转（计划裁定 6）。**

三个候选口径与取舍：

| 候选 | 内容 | 取舍 |
|---|---|---|
| A | `0.5.0 → 1.2.0`（按计划标题「目标 1.2.0」照做） | **否**。1.2.0 的语义是「1.0.0 之上两代增量」，而 **1.0.0 从未宣布**（P3/P4 两轮清单的 PASS_WITH_LIMITATIONS 都明写 0.5.0 不是用户可见的分析产品）；跳版让对外接口沉默跨版，违反 `JPA-09-005` §3 原则 1 / 原则 6 |
| B | 本轮补宣布 M3=1.0.0 再连跳 1.2.0 | **否**。M3 达成条件含被 P3/P4 判「属下一轮」的分析 / UI WP 的**产品可见性**（导航翻转、Desktop 页），本轮一条没做（O1 冻结）；用 P5 的库能力反向推定 M3 达成是入口文档裁定 §1 失效条件明确禁止的 |
| C | **停在 `0.5.0`，把 P5 记为「0.5.0 之上的库能力增量，未对外发布」** | **采纳**（与 P4 裁定 C 同构）。P5 的可交付性由**代码与证据**承担（`jpa memory analyze --top/--histogram/--dominators/--path/--leak-candidates/--policy` 与 `jpa gc metrics/efficiency` 八条命令真实可用，28 步门禁 PASS），而不是由版本号背书 |

**由此推出的对外口径**：延续 P4 D-70 的**内部不自洽**并扩大——CLI 现有 memory / gc 六条新命令（用户可见），`app-desktop` 的内存 / GC 页未翻转（用户不可见）。**处置**：同 P4——不为此单独发版，§4.1 限制第 4 条讲清楚，「CLI 出口是否算产品可见性」由 M3 收口轮回答（⇒ **R-55**）。**解锁条件（唯一）**：M3 收口轮宣布 1.0.0 后，P5 能力随版本发布且**同轮**执行 nav 翻转；「版本 bump」与「导航翻转」不得只做一个。

### 1.2 计数口径（固定四式，逐字沿用 P3/P4 §1.2；本段是 §1 测试数字的算法）

```bash
LOG=docs/reports/evidence/20261203T013941Z/04-test.log
grep -cE '^test [^ ].* ok$' "$LOG"          # passed   → 1 991
grep -cE '^test [^ ].* FAILED$' "$LOG"      # failed   → 0
grep -c '^test result: ok' "$LOG"           # 测试目标 → 104
awk '/^test result:/{s+=$8} END{print s+0}' "$LOG"   # ignored → 5
```

**`awk` 取 `$8` 而不是 `$4`**（P3 踩过的坑沿用）：`test result: ok. 4 passed; 0 failed; 2 ignored` 里 `$4` 是 passed、`$8` 才是 ignored。

**主 workspace `ignored = 5` 的逐项构成**（与 P4 相同的五项，P5 未新增 ignored）：

1. `the_peak_follows_key_cardinality_and_not_the_sample_count`（`crates/analysis-cpu/tests/resource_budget.rs`，P4 既有——P5 的同型文件**未建** ⇒ **D-90**）；
2. `a_key_budget_caps_the_peak_and_says_so`（同文件，P4 既有）；
3. `cli_end_to_end_latency_matches_the_recorded_baseline`（`crates/app-cli/tests/perf_baseline.rs`，P3 起即在）；
4. `kernel_type_operations_are_measured_and_written_to_csv`（`crates/kernel/tests/bench_types.rs`，P3 起即在）；
5. `crates/kernel/src/procres.rs - procres::CountingGlobalAllocator (line 231)`——doctest（P3 已登记）。

poc workspace 五项：P4 的构成沿用 + POC-04 / POC-09 侧无新增 ignored（08-poc-test.log `awk` 同式得 5）。

## 2. 工作包一览（11 / 11 ACCEPTED，官方名取 `JPA-09-002` §10）

| WP | 交付物与验收锚点 |
|---|---|
| WP-P5-001 HPROF 文件结构解析 | `crates/parser-hprof/` `detector.rs` + `identifier.rs`；六级识别（魔数 + NUL + identifier_size ∈ {4,8} + 首记录自洽）；跨宽度回归 id4 vs id8 同一对象表；lib 22 例 + real_dump 6 例 ⇒ `acceptance/WP-P5-001/` |
| WP-P5-002 HPROF 对象记录解析 | `records.rs` + `heap_records.rs`；§3.4 六项要求逐条钉面；HotSpot 私有扩展**显式未支持**只中止当前段不 desync；两遍扫描补 field layout ⇒ `acceptance/WP-P5-002/` |
| WP-P5-003 HPROF 流式解析 | `stream.rs` 分块 + 两级索引（可复用）+ 七预算杠杆 + checkpoint 六字段；截断 / EOF / 真实截断臂不 panic；BatchWriter 流式 + OutcomeCounts 三档 ⇒ `acceptance/WP-P5-003/` |
| WP-P5-004 对象存储模型 | `domain/src/memory.rs`（18 例守卫：口径 / 身份快照上下文 / Root 不静默转零）+ `entity_store/hprof.rs`（往返三型 17→20）+ **ADR-007** 存储分工（A 臂 SQLite / B 臂列式；B 臂回读未实装 ⇒ D-87）⇒ `acceptance/WP-P5-004/` |
| WP-P5-005 对象引用图构建 | `analysis-memory/src/graph.rs` 紧凑索引图（u32 节点 + CSR 边）；十五类 Root 接虚拟超级根；`ReachabilityPolicy` 入口必填 ⇒ `acceptance/WP-P5-005/` |
| WP-P5-006 对象引用路径查询 | `paths.rs` nearest / all / to_root_group 三形态 + 排除引用链 + 多解歧义显式声明；`--policy` 旋钮穿透 CLI ⇒ `acceptance/WP-P5-006/` |
| WP-P5-007 Dominator Tree | `dominator.rs` Lengauer-Tarjan §5.5 十步 + §5.6 九变量 + 支配不变量；retained 两口径；CLI golden 对账 + PoC 三臂 ⇒ `acceptance/WP-P5-007/`（R-53 三处口径差逐字登记） |
| WP-P5-008 内存热点分析 | `hotspot.rs` 直方图 / 实例数 / Shallow / 大对象 / 大集合 / ClassLoader 保留量；Top-N 固定堆==全排序；活体对照以 Stage 0 采集件参与三臂 ⇒ `acceptance/WP-P5-008/` |
| WP-P5-009 泄漏候选分析 | `leak.rs` **候选制**（永不输出「泄漏」结论）：h1~h4 触发面成对验证 + reason / 证据链 / 置信标签 / 反证条件 + 禁词机械可检 ⇒ `acceptance/WP-P5-009/` |
| WP-P5-010 GC 指标体系 | `analysis-gc/src/metric.rs` Allocation / Promotion / Occupancy / Cause；分母窗口显式声明；**分臂不合并**、Unknown 臂绝不默认 Serial；空语义三态 ⇒ `acceptance/WP-P5-010/` |
| WP-P5-011 GC 效率分析 | `efficiency.rs` + `diff.rs`；Overhead / 频率 / 回收效果 / 跨域共现（**相关性 ≠ 因果**机械可检）；差分 verdict 强制入口、负例 ≥ 半数 ⇒ `acceptance/WP-P5-011/` |

跨包件：Stage 7.1 CLI 八用例（`crates/app-cli/tests/memory_gc.rs`）+ Stage 7.2 报告六模块（`application/src/report/{memory,gc}.rs` JSON+Markdown 含免责段）+ 架构守护 10 例（roster 24）+ fuzz 闭环四件，归属见矩阵 **§3.6** 对应行。

## 3. PoC 与裁定

| PoC | 判定 | 依据 |
|---|---|---|
| **POC-04**（HPROF 解析） | **PASS**（`23-poc-04` rc=0 + `23b-poc-04-selftest` 防空跑自证） | 11 个解析面 + §7.4 十项关键实验（含解析中断恢复）+ §7.5 六条通过条件判定表 + §7.6 四条禁令负例；H0–H4 五档四维记录（对象数 / 边数 / 大小 / Root 数），H3 达到 2 320 档（`GD-P24`），NOT_REACHED 无 |
| **POC-09**（对象图 / 支配树 / retained） | **PASS**（`24-poc-09` rc=0 + `24b` 构造图定义法自测） | §12.3 八项算法实测（Lengauer-Tarjan 十步九变量）；**三臂交叉**：内生真值 / Python `dominator_ref.py`（独立实现）/ `jcmd GC.class_histogram` 活体；16 GiB 资源专项（`CountingGlobalAllocator::peak_bytes()` 峰值随对象数 / 边数增长） |
| POC-05 / POC-10 | **PASS(CONDITIONAL) 沿用** | 21/21b/22/22b 四步本轮复跑保持 rc=2 判定表成立，限制三处披露不变（P4 D-44 同款） |
| ADR-007 | 已落盘 `docs/adr/JPA-ADR-007-P5内存与GC数据存储分工.md` | 计划 Stage 3.3 要求的选型裁定（POC-07 §8.3 三条事实：A 臂建索引贵 41 倍 / B 臂三类过滤无二级索引）；**B 臂回读未实装 ⇒ D-87** 写入 ADR 尾节 |

## 4. M5 出口条件判定表（对照计划 Summary 与 `JPA-09-005` §4.6）

| 出口条件 | 判定 | 证据 |
|---|---|---|
| POC-04 / POC-09 PASS（含 H0–H4 数据集基准与 Retained Size 交叉验证） | **满足** | §3 两行；三臂交叉判定表在 24-poc-09 日志；H0–H4 四维记录齐 |
| 11 个 WP 全部交付（4 Epic） | **满足（库能力侧）** | §2 十一行 ACCEPTED；CLI / 报告 / fuzz 出口齐 |
| 三 crate 架构接线 + 守护测试 | **满足** | `architecture_guard` 10 例 PASS（roster 24 集合相等 + acyclic + 禁边 + 门面重导出第 5 解析器） |
| 门禁 `--offline --fuzz` 全绿 28 步 | **满足** | §1 唯一权威门禁轮行（结论=PASS / FRESH） |
| fuzz 第 5 目标 + 语料 + 基线文档 | **满足** | `P5-Fuzz-基线.md`；语料 97 条；**本轮 fuzz 挖出并闭环一条真实 panic**（§5 fuzz 处置记录） |
| golden 对账逐数字 | **部分满足** | parse 层五项计数逐项一致；支配树 / retained / 边三数存在口径差（**R-53**，逐字登记非隐藏），逐数字对账顺延下一轮（P4 D-68 先例） |
| CLI/Desktop parity（同一 HPROF 语义一致） | **未验** | Desktop 无 memory/gc 页（导航未翻转 ⇒ D-61 口径 / **R-55**），Test Plan 该条本轮无从执行，随 M3 收口轮解除 |
| 16 GiB 上界的溢写 / 降级 / 拒绝三态实测 | **PoC 侧满足，产品侧未建** | POC-09 资源专项已实测；产品侧 `resource_budget.rs` + `baseline.sh` 接线未落地 ⇒ **D-90** |
| B 臂（数据集列式回读）可用 | **未满足** | `jpa memory analyze` 仅 `--file` 入口 ⇒ **D-87**（入口文档已登记，R-54 跟踪） |
| 版本 1.2.0 / M5 发布 | **不适用** | §1.1 裁定 C：M5 记为 0.5.0 之上的库能力增量，不对外发布 |

### 4.1 M5 结论

**PASS_WITH_LIMITATIONS（版本停在 0.5.0，不对外发布）**。库能力全链交付且 28 步权威门禁 PASS；限制四条：(1) B 臂回读未实装（D-87）；(2) 产品侧规模实测基准未落地（D-90）；(3) golden 三处口径差未闭合（R-53）；(4) CLI 可见而 GUI 不可读的不自洽（R-55，M3 收口轮解除）。M5 ≠ 1.2.0 发布（§1.1 裁定 C）；「M5 达成」的完整语义须等 M3 收口轮宣布 1.0.0 并翻导航后才可主张。

### 4.2 未达成项（属下一轮，不得被读成本轮已完成）

1. **B 臂（数据集列式回读）**：`jpa memory analyze --dataset <id>` 通道与列式存储选型落地（⇒ D-87 / R-54）。
2. **产品侧 `tests/resource_budget.rs`**（analysis-memory / analysis-gc）+ `scripts/baseline.sh` 接线：峰值随对象数 / 边数增长、超预算三态、并行分片不变性（⇒ D-90）。
3. **golden 三处口径差闭合**（R-53）：unreachable 44/45（虚拟 super-root 口径）、retained 4 496/4 180（节点口径）、reference_edges 198/206（ClassDump 链接边）——逐数字对账与单数字单口径。
4. **Desktop 内存 / GC 页导航翻转**（R-55，M3 收口轮）。
5. **真实泄漏案例与跨域真实数据**（D-89）：无 ground truth 不伪造命中率；CPU profile × GC 日志同窗对齐无真实数据案例。

## 5. 偏差（本轮新开 D-89 / D-90；D-79~D-88 已在入口文档登记）

| # | 偏差 | 处置 |
|---|---|---|
| **D-89** | **真实数据面限制族**：GD-P10 仅 small 档入库（medium 档 GD-P11 不入库只记 sha256，POC-04-scale 三档为合成放大）；`1.0.1` 之前的 Experimental 版本尾、JRockit 类 Root 变体、`-XX:+PrintPromotionFailure` 类增强字段均无真实夹具；活体 `GC.class_histogram` 未重采（用 Stage 0 固定采集件）；无真实泄漏 ground truth；跨域共现只有构造面 | 影响与范围写入对应 README §7 与风险 **R-53**；逐条披露不冒充 |
| **D-90** | **产品侧规模实测基准未落地**：plan Test Plan 明文要求的 `resource_budget.rs`（`#[ignore]`，`baseline.sh` 调）在 analysis-memory / analysis-gc 两侧未建——`crates/analysis-memory/tests/` 只有 `common/` 构造器，库内只有预算**常量守卫**三例（`the_conservative_bound_is_the_smaller_node_count` 等），「峰值随对象数 / 边数增长」的实测曲线与 1/2/4/8 worker 分片不变性断言面未建（PoC 侧 POC-09 资源专项**已**实测，缺口仅在产品回归面） | 登记 §4.2 第 2 条顺延下一轮；风险 **R-53** 关联登记「先例 P4 D-68：结构论断不冒充实测曲线」 |
| （沿用 D-79） | 三 crate 而非计划字面的 2 crate（裁定 1） | 入口文档 D-79 |
| （沿用 D-87） | B 臂未实装 | 入口文档 D-87 / R-54 |

### 5.1 门禁轮记录（权威轮前的两次作废，全程如实）

1. **作废轮 1**（evidence `20261203T013720Z`，已删除）：`01-fmt` 红——`crates/app-cli/tests/memory_gc.rs:307` 与 `crates/parser-thread-dump/tests/fuzz_regressions.rs:194` 两处折行不合 rustfmt。处置：`cargo fmt --all` 修复，作废轮证据目录删除（唯一权威原则）。
2. **作废轮 2**（evidence `20261203T013813Z`，已删除）：`03-clippy` 红 4 处，全在 `memory_gc.rs`（`error_message` 死代码 / `manual_range_contains` / `manual_contains` ×2）——**上轮只跑过单包 clippy（`-p jpa-parser-thread-dump`），全 workspace `--all-features` 臂未自验**。处置：删死方法 + `(1..=5).contains(&top)` + `families.contains(&"G1"/&"Unknown")`；全 workspace clippy 复验后才重跑。⇒ 纪律偏差 **PD-19**。
3. **权威轮** `20261203T013941Z`：28 步 23 PASS + 4 CONDITIONAL + 1 SKIPPED，结论=PASS。fuzz 崩溃闭环发生在基线轮（**先于**门禁轮），门禁轮 `20-fuzz-smoke` 五目标零崩溃。

### 5.2 fuzz 真发现处置记录（本轮核心事件，非偏差）

`parse_thread_dump` 基线轮第 10 627 次执行触发 P3 交付物真实 panic（`grammar.rs:1000` 死锁段切片 `[1..0]`，行恰为 `":` 两字节）。闭环四件：`get + saturating_sub` 修复、回归用例 `a_bare_quoted_colon_line_inside_a_deadlock_section_never_slices_backwards`（`fuzz_regressions.rs` 4→5 例）、种子 `18-deadlock-bare-quoted-colon.txt` 入库（`seed-corpus.sh` 唯一生成器）、同会话语料复跑 `Done 24844 runs` 零崩溃。三轮 fuzz 每轮都在前轮修完后暴露新分支——「修了首轮崩溃不等于零崩溃」第三次实证。

### 5.3 自审命中

清单定稿核对中命中两处：(1) 台账 CSV 的既有行 `JPA-WP-P2-001` 字段数 15（Acceptance 描述含英文逗号，P2 轮遗留）——本轮不动历史行，仅记录（改判定不改数的先例）；(2) 本清单 §1 初稿把 workspace 成员写成 23——按 `summary.txt`「主 workspace」行实测 24 crate 复算改正（`members=["crates/*"]` 单行 glob 导致 grep 误数的坑，与 P4 D-76 同族）。

## 6. 证据索引

| 证据 | 路径 |
|---|---|
| 唯一权威门禁轮（28 步） | `docs/reports/evidence/20261203T013941Z/`（28 份 step log + summary.txt + index.md；`index.md` 已登记 `docs/reports/evidence/index.md`） |
| Fuzz 基线报告 | `docs/reports/fuzz/P5-Fuzz-基线.md`（会话 `fuzz/sessions/20261203-091211-p5-baseline/` 与 `.scratch/` 驱动件不入库） |
| 验收证据（八节 × 11） | `docs/reports/acceptance/WP-P5-001~011/README.md` |
| 入口判定与裁定 | `docs/reports/JPA-P5-入口门禁判定与合规偏差.md`（D-79~D-88 / PD-15~PD-18 / R-46~R-52） |
| 台账 / 矩阵 / 风险 | `docs/reports/JPA-P1-工作包台账.csv`（WP-P5 十一行）· `docs/reports/JPA-P0-003-追溯矩阵.md` **§3.6** · `docs/reports/JPA-P0-技术风险登记表.md`（R-53~R-55） |
| ADR | `docs/adr/JPA-ADR-007-P5内存与GC数据存储分工.md` |
| PoC 报告与原始件 | `poc/reports/POC-04-实验报告.md` / `POC-09-实验报告.md` + `poc/reports/data/POC-04-*` / `POC-09-*` |
| 门禁脚本与增量校验 | `scripts/quality-gate.sh`（FUZZ_TARGETS 五目标）· `scripts/verify-increment.sh P5R1 <本轮 04-test.log>`（三段等价比对，O9） |

## 7. 纪律偏差（本轮新开 PD-19；PD-11 为既有条目复命中）

| # | 偏差 | 教训 |
|---|---|---|
| **PD-19** | Stage 7.1/7.2 新增测试文件（`memory_gc.rs` / `fuzz_regressions.rs`）在交接给门禁轮前，自验命令是**单包** `cargo clippy --offline -p jpa-parser-thread-dump --all-targets`，未覆盖跨包测试目标的全 workspace `fmt` / `clippy --all-features` 臂 → 权威门禁轮前连续两次作废（fmt 红 2 处、clippy 红 4 处），浪费两轮启动 | **门禁轮之前必须先跑与 01/03 步同命令的全量自验**（`cargo fmt --all -- --check` + `cargo clippy --offline --workspace --all-targets --all-features -- -D warnings`），单包绿 ≠ 全 workspace 绿 |
| （PD-11 复命中 ×2） | 本轮两次 phantom 空格：风险登记表追加时从终端输出抄原文含 phantom 空格致匹配失败；`seed-corpus.sh` 编辑时 new_text 在 CJK 旁引入 phantom 空格（「held by thread：」）——均以文件读取工具取原文 / python3 `assert count==1` 精确替换修复 | 既有 PD-11 教训再证：CJK 上下文的字符串匹配与写入，一律以文件工具读到的字节为准，不用终端显示 |
