# JPA-P6 首轮交付物清单

依据 `JPA-09-005` §4.7（P6 目标 / 出口条件）与计划 `P6_线程锁与调用链分析`（M6 / 库能力全交付，版本停 `0.5.0`）；工作包定义 `JPA-09-002` §11（`JPA-WP-P6-001~012`）+ §10 的 P3 遗留 `WP-P3-010 / 011`（按裁定 **O2** 并入本轮补账）；PoC 判据 `JPA-09-004` §14 / §15；证据闸门 `JPA-09-002` §16.2 / §16.3。入口判定、四条关键裁定与九条偏差住在 `docs/reports/JPA-P6-入口门禁判定与合规偏差.md`（下称**入口文档**，偏差 **D-91~D-99** / 纪律偏差 **PD-20~PD-28** / 风险 **R-56~R-64** 已在彼登记），本文件是 **P6 首轮的出口证据与易变数唯一权威**；新偏差自 **D-100** 起、纪律偏差自 **PD-29** 起、新风险自 **R-65** 起（三项均已同步登记 `docs/reports/JPA-P0-技术风险登记表.md`，主表行数 64 → **65**）。

## 0. 已裁定口径

| # | 口径 | 内容 |
|---|---|---|
| O1 | **版本与可见性冻结** | `[workspace.package] version` 保持 **`0.5.0`**（`Cargo.toml:13` 即证据）：不 bump 1.3.0、不宣布 1.0.0；`app-desktop` 的 `nav.rs` `View` 仍只 `{Overview, Tasks, Settings}`，CPU / Memory / GC / Thread / Trace 五页保持 `Reserved`。§4.7 DoD 的「统一关联工作区」**不在本轮交付**。裁定与落盘处见入口文档 §0（同构先例 P4 **D-61** / P5 §1.1 裁定 C）⇒ **D-91** |
| O2 | **P3 遗留包并入本轮补账** | `WP-P3-010`（线程等待关系 + 锁拥有关系模型）随 Stage 2 建模 + Stage 4 算法落地，`WP-P3-011`（死锁候选检测）随 Stage 4 落地，台账各补一行 `ACCEPTED（P6 补账）`；`WP-P3-008`（基础 GC 分析）**不并**（与线程锁无底座关系，并入会把 GC 可见性轮的工作搬空）⇒ 无偏差，属计划内补交 |
| O3 | **OTLP 自研解码，零新增外部依赖** | 手写 protobuf wire reader + proto3 JSON 映射：不引 `prost` / `opentelemetry-proto` / `tonic`，不产 `build.rs`、不把 `protoc` 纳入构建。偏离 `JPA-03-009 §18.2` ⇒ **D-93**，**规范回写已在本轮落地**（`JPA-03-009 §18.2` 追加「本仓库的实施口径」段，含四项强制约束） |
| O4 | **不建 `collector-otel`** | 离线 OTLP 文件接入归 `parser-otel` + `data-format`（builtin 第 6 位）组合根；`collector-otel` 随 P7 在线门禁建档 ⇒ **D-92** |
| O5 | **PoC 判定诚实性** | POC-12 判 **PASS_WITH_LIMITATIONS**（`25-poc-12` 退出码 2 = 门禁计通过、`25b-poc-12-selftest` rc=0 防空跑）；POC-11 三项补验 **V1~V5 5/5 PASS** 并入 `18-poc-11` 判据（该步探针从 1 段扩到 2 段 ⇒ PD-23，P5 归档轮不再可用作 P6 证据）；`16/21/21b/22/22b` 五步维持 **PASS(CONDITIONAL)** 沿用判定，不写成 PASS |
| O6 | **并行度** | 分析出口**单线程确定序**（P4 O6 / D-57 沿用）。本轮未新建 1/2/4/8 worker 的「不重不漏」断言面，P5 的 **D-90** 原样保留、不由 P6 吸收 |
| O7 | **domain 是唯一语义真相** | 新枚举落 `domain/{lock,thread,trace}.rs`（落库映射 `EntityMapping` **21 → 24**；计划 Summary 写「20 → 23」，其基线值沿用 `JPA-P5-执行状态与剩余工作.md:114` 的「20（17+3）」，而 `ce34bb1` 实测 **21（18+3）**，两端各差 1 ⇒ §5.3 第 6 条）；关联词汇的**唯一定义地是 `kernel::{Confidence, ConfidenceLevel}`、三元组载体是 `domain::relation::CorrelationMetadata`**（计划字面写「复用 `query::correlation`」，但三个 analysis 包的允许依赖只有 `jpa-kernel` + `jpa-domain`，照字面做就是跨层违规 ⇒ **D-102**），由 `architecture_guard::the_correlation_confidence_vocabulary_has_exactly_one_owner` 对四个新 crate + `domain` 逐个实跑断言无第二套定义（⇒ R-61）；死锁 / 锁竞争 / 关联语义与 `JPA-04-007` 定稿面逐条对齐（⇒ R-56） |
| O8 | **提交节奏** | 每 Stage 一个 commit（`78c05f1` Stage 0 / `97b1584` 1 / `69b89b6` 2 / `1fcb509` 3 / `7936afb` 4 / `fba7cc1` 5 / `1bbe794` 6.1+6.2），Stage 6.3~6.7 收尾合成**单一 commit**（与 P5 O8 同构）；门禁轮时刻的工作树构成见 §1「Git 状态」行 |
| O9 | **文档纪律** | 易变数唯一权威在本文件 §1 / §1.1；证据覆盖当前代码以 **`src_digest` 内容哈希优先于 mtime**。本轮作废轮 `20261203T154532Z`（`06-poc-fmt=FAIL`）如实留档并记 §5.1，权威轮为整轮重跑的 `20261203T161148Z` |
| O10 | **环境前提** | macOS arm64 单机、无网（全程 `--offline`）、无 OTel SDK 产物、Docker daemon 未运行；JDK 21.0.13.1 arm64 + JDK 1.8.0_202 x86_64（Rosetta），**JDK 25 臂无法实测**；`protoc 35.1` 在本机但不参与构建 ⇒ 兼容性结论只在单机双 JDK 成立（**D-97**，与 P5 D-89 同族） |

## 1. 交付基线（易变数唯一权威）

| 项 | 值 | 证据 |
|---|---|---|
| **唯一权威门禁轮** | `docs/reports/evidence/20261203T161148Z/`：`scripts/quality-gate.sh --offline --fuzz --baseline`，**30 步 = 24 PASS + 6 PASS(CONDITIONAL) + 0 SKIPPED**（复算式 `grep -cE '^[0-9]{2}[a-z]?-[a-z0-9-]+=(PASS\|SKIPPED)' summary.txt` → **30**；步名全集 `01..12` / `16..19` / `21` / `21b` / `22` / `22b` / `23` / `23b` / `24` / `24b` / **`25` / `25b`** / `13` / `14` / `20` / `15`，比 P5 的 28 步多 `25-poc-12` / `25b-poc-12-selftest`，且 `13-baseline` 本轮因显式 `--baseline` 由 SKIPPED 转 PASS）；`20-fuzz-smoke=PASS`（**六目标**各实跑 31 ~ 32 s：`parse_jfr` / `parse_gc_log` / `parse_thread_dump` / `parse_profile` / `parse_hprof` / `parse_otel`）；`15-redact-scan=PASS`；时效三行 `latest_code_mtime=1796313876`（2026-12-03T16:04:36Z）< `archive_started=1796314308`（16:11:48Z）+ `src_digest=1d2fad64457ec8f7` → **`证据时效=FRESH`、`结论=PASS`** | 该轮 `summary.txt` + `index.md` + **`counts-1.2.txt`（本轮新增：四式与步数的输入命令逐字归档件）** + `20-fuzz-smoke.log` |
| 门禁轮的 Git 状态 | HEAD = **`1bbe794bca7e7181b27b27958094a63da1c1ed52`**（main，Stage 6.1+6.2）；轮次时刻工作树含 Stage 6.3~6.6 的文档 / golden / fmt 修复与 14 份验收 README 未提交（⇒ O8 收尾单 commit） | 同轮 `summary.txt`「Git 提交」「工作树状态」两行 |
| 工具链 | rustc **1.99.1** (58cf8f9c3 2026-10-13) / cargo 1.99.1 (5f94df478 2026-08-27) / clippy 0.1.99，全程 `--offline` | 同轮 `summary.txt` 头部 |
| **主机口径（两件事，不得混用）** | 门禁 `summary.txt` 自述 **`Darwin 25.6.0 arm64`**（这是 `uname -r` 的内核版本）；`sw_vers -productVersion` 的产品版本是 **`26.7.3`**。本轮报告一律同时写两者并标明口径来源 | 同轮 `summary.txt`「主机」行 vs `sw_vers -productVersion` |
| **测试总量（交付态）** | 主 workspace **2 330 passed / 120 个测试目标 / 5 ignored / 0 failed**；poc workspace **484 passed / 42 个测试目标 / 5 ignored / 0 failed**。按 §1.2 固定四式从同轮 `04-test.log` / `08-poc-test.log` 算出（P5 是 1 991 / 104 与 440 / 36） | 同轮两份日志 |
| **逐 crate 归集（闭合校验）** | 93 个 binary 行的 passed 求和 = **2 330**，与 §1.2 四式逐数相等。本轮四个直接目标：`analysis-thread` **63**（lib 37 + `deadlock.rs` 14 + `guardrails.rs` 12）、`analysis-lock` **32**（全 lib，无 `tests/`）、`analysis-trace` **61**（lib 48 + `golden_trace.rs` 13）、`parser-otel` **104**（lib 83 + `real_dump` / `gd_p20_regression` / `fuzz_regressions` 各 7）；周边 `domain` 311、`data-access` 153、`application` 139、`app-cli` 60（8 个 bin）、`data-format` 32 | `POST-DOCS-VERIFY-P6R6-percrate-count.txt`（生成件 `.scratch/p6-percrate-count.py`） |
| workspace 成员 | **28 个 crate**（P5 的 24 + `parser-otel` / `analysis-thread` / `analysis-lock` / `analysis-trace`）；`Cargo.lock` 里 **28 个 `jpa-*` 包全部 `0.5.0`**（无半 bump） | `ls -d crates/*/ \| wc -l`；`grep -c '^name = "jpa-' Cargo.lock`；同轮 `summary.txt`「主 workspace」行 |
| **模型与存储接线增量（计划 Summary 的六项逐条对账）** | ① crate 24 → **28** ✓；② `EntityMapping` 实现 **21 → 24**（新增 `LockEvent` / `LockContention` / `ThreadLifecycleEvent`，住 `entity_store/lock.rs`），`architecture_guard.rs:710` 下限断言同步为 **24**——计划写的「20 → 23」基线差 1；③ `DOMAIN_TABLES: [TableSpec; 46]` → **49**（`migration.rs:120`）+ `:895/:897` 两处 pinned assert **49 / 60**（`ALL_TABLES` 57 → 60），`INFRA_TABLES` 不动 ✓；④ `data-format` builtin 解析器 5 → **6**（`builtin.rs:18` 引 `OTLP_PARSER_ID`）✓；⑤ fuzz 目标 5 → **6**（`quality-gate.sh:95` 的 `FUZZ_TARGETS` 六名 + 集合相等断言）✓；⑥ 门禁步数 28 → **30** ✓ | `grep -rc 'impl EntityMapping for ' crates/data-access/src`；`grep -n 'TableSpec; 49\|assert_eq!(DOMAIN_TABLES.len(), 49)\|assert_eq!(ALL_TABLES, 60)' crates/storage/src/sqlite/migration.rs` |
| poc 成员 | **13 个**（P5 的 12 + **`poc-12-trace`**） | `ls -d poc/poc-*/ \| wc -l`、同轮 `summary.txt`「poc 成员」行 |
| **体积（可复算）** | `git diff --numstat -M ce34bb1 -- crates fuzz tests poc` 的 `.rs` 新增 **39 481 行**（`*/src/*` 30 732、`*/tests/*` 8 684）、删除 94 行。基线 `ce34bb1` = P5 收口（即 Stage 0 commit `78c05f1^`，全轮起点） | 上述一条命令 |
| 夹具与 golden | `tests/fixtures/INDEX.csv` 55 → **60 行**（GD-P25~29 五件 OTLP 夹具入账）；`tests/golden/` 共 **20 份 YAML**（P5 的 15 + `trace/` 3 + `thread/` 2）；**git 跟踪夹具 338 文件**，磁盘 `tests/fixtures` 见下行（`raw/` 大件按 P5 裁定 3 不入库、脚本可重建）；`bash tests/fixtures/scripts/verify.sh --index` 与全量断言 **rc 0** | `git ls-files tests/fixtures \| wc -l`；入口文档 §4 |
| **golden 来源合规（R-64 缓释步）** | 按 golden 块头写的来源命令**逐块重跑并 diff**：`otlp-census.py` / `waitgraph-census.py` 两路 **291 项逐键比对、0 不一致**；POC-11 对账 **11/11 agree**；**20 份 golden 全部可被 YAML 解析**（本轮顺手把三份 `thread/` 件的 `cycles_detail` 从「序列 + 映射同键混排」改成 `hops:` 嵌套——该畸形此前能全绿是因为仓内从未机械解析过 golden ⇒ **PD-30**） | `POST-DOCS-VERIFY-P6R6-golden-source-check.txt`（生成件 `.scratch/p6-golden-source-check.py`） |
| **fuzz 基线** | **六目标**（新增 `parse_otel`）各实跑 **132 ~ 147 s** 全 rc=0：exec `1 303 / 4 413 / 21 879 / 14 019 / 65 028 / 44 741`（jfr / gc_log / thread_dump / profile / hprof / otel）；`artifacts` 差集 **0**；加长轮 `parse_otel` **303 s / 145 864 runs**（`-seed=20261203`，cov 3 242 → 3 978 → 4 218）、复跑 80 121 runs `deadly=0`；受控注入反证 rc=1 + `panicked at src/lib.rs:27:39` + deadly signal + 现场 31 B + 回滚 `diff` 0 行；语料 97 → **124 条 / 2 313 775 B**（otel 27 条）。**本轮零新崩溃** | `docs/reports/fuzz/P6-Fuzz-基线.md` §4/§5/§6/§7（`fuzz/sessions/20261203-232350-p6-baseline/` 不入库） |
| **轮次副作用件（本轮一并入库）** | 门禁整轮重跑覆写 `poc/reports/data/` **33 个文件**（POC-02/04/05/06/07/08/10/11/15 的 console 与 JSON，变动是完成时刻、耗时、pid 与实测抖动数字）；`13-baseline` 向 `docs/reports/baseline/{build-time,cli-latency,kernel-types}.csv` **追加 6 / 6 / 44 行**（作废轮 + 权威轮各一批），并把本轮快照另存 `20261203T161148Z/baseline/`。基线三臂本轮读数：cli `version` 中位 5 ms（门槛 20）、`doctor` 4 ms（20）、`task-submit-demo` 36 ms（46）、`hot-touched-kernel` 62 s ⇒ **无 perf 回归** | `git status --porcelain poc/reports/data \| wc -l` = 33；同轮 `13-baseline.log` 尾段（`raw/20261203T162731Z` 不入库） |
| 磁盘读数（定稿实测） | 数据卷 **228 GiB 总 / 168 已用 / 35 可用（83%）**；`tests/fixtures` 磁盘 **3.2 G** | `df -g .`；`du -sh tests/fixtures` |

### 1.1 版本口径裁定（计划要求的落盘处；本节是「P6 对外是什么版本」的唯一出处）

**裁定：本轮不 bump、不宣布。`[workspace.package] version` 保持 `0.5.0`，`Cargo.toml:13` 即证据。导航不翻转（O1）。**

| 候选 | 内容 | 取舍 |
|---|---|---|
| A | `0.5.0 → 1.3.0`（按 §4.7 的「M6 之后第三代」字面推进） | **否**。1.3.0 的语义是「1.0.0 之上三代增量」，而 **1.0.0 从未宣布**（P3/P4/P5 三轮的 PASS_WITH_LIMITATIONS 都明写 0.5.0 不是用户可见的完整分析产品）；连跳等于让对外接口沉默跨三代，违反 `JPA-09-005 §3` 原则 1 / 原则 6 |
| B | 本轮补宣布 M3=1.0.0 再连跳 1.3.0 | **否**。M3 的达成条件含「产品可见性」（Desktop 页与统一关联工作区），本轮一条没做（O1 冻结，§4.7 的那两项明确不在范围内）；用 P6 的库能力反推 M3 达成是入口文档 §1 失效条件明文禁止的 |
| C | **停在 `0.5.0`，把 P6 记为「0.5.0 之上的库能力增量，未对外发布」** | **采纳**（与 P4 裁定 C、P5 §1.1 裁定 C 同构）。P6 的可交付性由代码与证据承担——CLI 九条新命令（`jpa thread lifecycle/virtual/pool/deadlock`、`jpa lock contention/graph`、`jpa trace tree/critical-path/link`）真实可用、30 步门禁 PASS，而不是由版本号背书 |

**由此推出的对外口径**：延续 P4 D-70 / P5 §1.1 的**内部不自洽**并第三次扩大——CLI 现有 thread / lock / trace 九条命令（用户可见），`app-desktop` 五个能力页全 `Reserved`（用户不可见）。**处置**：同前两轮，不为此单独发版，§4.1 限制第 4 条讲清楚。**解锁条件（唯一）**：M3 收口轮宣布 1.0.0 后，P6 能力随版本发布且**同轮**执行 nav 翻转；「版本 bump」与「导航翻转」不得只做一个（⇒ **D-91** / **R-55**）。

### 1.2 计数口径（固定四式，逐字沿用 P3/P4/P5 §1.2；本段是 §1 测试数字的算法）

```bash
LOG=docs/reports/evidence/20261203T161148Z/04-test.log
grep -cE '^test [^ ].* ok$' "$LOG"                  # passed   → 2 330
grep -cE '^test [^ ].* FAILED$' "$LOG"              # failed   → 0
grep -c '^test result: ok' "$LOG"                   # 测试目标 → 120
awk '/^test result:/{s+=$8} END{print s+0}' "$LOG"  # ignored  → 5
```

poc workspace 同四式跑 `08-poc-test.log` → **484 / 0 / 42 / 5**。

**`awk` 取 `$8` 而不是 `$4`**（P3 踩过的坑沿用）：`test result: ok. 4 passed; 0 failed; 2 ignored` 里 `$4` 是 passed、`$8` 才是 ignored。

**主 workspace `ignored = 5` 的逐项构成**（与 P5 **逐项同名**，P6 未新增 ignored）：

1. `a_key_budget_caps_the_peak_and_says_so`（`crates/analysis-cpu/tests/resource_budget.rs`，P4 既有）；
2. `the_peak_follows_key_cardinality_and_not_the_sample_count`（同文件，P4 既有）；
3. `cli_end_to_end_latency_matches_the_recorded_baseline`（`crates/app-cli/tests/perf_baseline.rs`，P3 起即在）；
4. `kernel_type_operations_are_measured_and_written_to_csv`（`crates/kernel/tests/bench_types.rs`，P3 起即在）；
5. `crates/kernel/src/procres.rs - procres::CountingGlobalAllocator (line 231)`——doctest（P3 已登记）。

**这条对照本身就是结论**：P6 新增 339 个测试目标内的用例（1 991 → 2 330）**没有靠 `#[ignore]` 藏任何一条**，也没有把 P5 的五项转成执行；poc 侧五项 ignored 的构成同 P5 沿用（`08-poc-test.log` 同式得 5）。

## 2. 工作包一览（12 + 2 补账 = 14 / 14 ACCEPTED，官方名取 `JPA-09-002` §11 / §10）

| WP | 交付物与验收锚点 |
|---|---|
| WP-P6-001 线程生命周期分析 | `analysis-thread/src/lifecycle.rs` 10 例：状态变化永远是**推断**、消失不读成终止、RUNNABLE 不借 CPU 归属、时钟不可归一时窗口**缺席**而不是零；同名线程报歧义不自动配对 ⇒ `acceptance/WP-P6-001/` |
| WP-P6-002 虚拟线程分析 | `virtual_threads.rs` 11 例：Carrier 的 CPU 绝不挪给虚拟线程；精确 / 下界 / 无上界三档分立；身份判定**双路径两侧**都留用例；tid 交叠用真实数字断言；不写「兼容 JDK 25」⇒ `acceptance/WP-P6-002/`（⇒ R-60 / D-97） |
| WP-P6-003 线程池分析 | `pool.rs` 16 例：容量不足需「队列增长 + 活跃数顶到 maximum」双条件；无界积压不报拒绝风险；缺计数是 `indeterminate` 不是零；混池序列拒绝、时间倒序上报不静默排序；单快照无趋势（库内 + CLI 黑盒双侧）⇒ `acceptance/WP-P6-003/` |
| WP-P6-004 锁事件规范化 | `analysis-lock/src/normalize.rs` 11 例：四种 dump 形态不塌缩成一个；`jstack -l` 缺 ownable 段读 **ABSENT** 不读零持有；未知行保留原文并计数；无地址不造 `lock_id`；快照行绝不带时长；每条事件带指回锁行的 locator ⇒ `acceptance/WP-P6-004/` |
| WP-P6-005 锁竞争分析 | `contention.rs` 12 例：四口径永不合并成一个数；JFR 自报值是**下界**；持有时间只给界不实测；热点按观测次数排序不对下界取均值。本轮实测新发现 ⇒ **D-100 / R-65**（跨快照重复计数，`distinct_relations_in_stats` 披露）⇒ `acceptance/WP-P6-005/`（**ACCEPTED 带披露**） |
| WP-P6-006 锁依赖图 | `graph.rs` 9 例：等待图与锁视图**同源投影**、每边只落一个视图；悬挂边保持可见不静默删；一锁多持有者全留；无证据边不参与成环。GD-S07 `edges` = 4 实 + 4 悬挂 = 8 与产品侧 `resolved_edge_count = 4` 对齐 ⇒ `acceptance/WP-P6-006/` |
| WP-P6-007 异步上下文关联 | `analysis-trace/src/async_context.rs` 9 例 + `golden_trace.rs::c3_pool_reuse_yields_no_cross_request_misattribution`：worker 永不证明请求身份；跨请求泄漏负例与反向检出**成对**；空用例列表不能过门（防「0 误归属」假绿）。GD-P25 实测 `reuse_worker_count` 12 且误归属为空 ⇒ `acceptance/WP-P6-007/` |
| WP-P6-008 逻辑调用关系分析 | `logical_call.rs` 6 例：同步 / 异步提交 / 异步执行 / 回调四类穷尽且无第五桶；**重叠根本没有构造关系的代码路径**（`overlap_has_no_construction_path_at_all`）；每条关系带 method / confidence / 端点；跨 trace parent 拒绝不降级。GD-P25 带 focus 实测 overlap 242 而 edges_from_overlap 0 ⇒ `acceptance/WP-P6-008/` |
| WP-P6-009 OTLP 数据接入 | `crates/parser-otel/` 六模块 lib 83 例 + `tests/` 21 例：内容证据 + 必需字段回读双门槛；JSON 不兜底 protobuf；表外字段号与未知 key 计数保留不读成零；`MAX_LEN = 16 MiB` / `MAX_DEPTH = 64`；base64 / hex 非法不 panic；空 parent 是根不是 0 号 id；Metrics / Logs 显式 Unsupported 计数（⇒ D-94）⇒ `acceptance/WP-P6-009/` |
| WP-P6-010 Trace 树分析 | `tree.rs` 9 例：伪造闸门是常量 `false`；悬挂 parent 不充根、缺失 parent 不补齐、链条止于缺口；自环不死循环。GD-P25 实测 90 根 / 84 挂载边 / 6 悬空父 / 0 补父 / 0 合成根，GD-P20 的 `orphan_parent_span_count` 1 未破 ⇒ `acceptance/WP-P6-010/` |
| WP-P6-011 Critical Path 分析 | `critical_path.rs` 9 例：重叠不成父边且禁词断言非空转；pair 预算未设拒绝遍历、耗尽则显式降级 `PARTIAL`；并行分支不累加进串行路径；异步交接输出为**时间缺口**。GD-P25 带 focus 实测 paths 90 / examined 5 499 / branching 6 / async_hops 30 / unrooted 6 ⇒ `acceptance/WP-P6-011/` |
| WP-P6-012 Trace 与 JVM 关联 | `jvm_link.rs` 15 例 + `golden_trace.rs` 13 例：已观测 / 推断 / 未验证 / 未关联**四桶分立**；tid 反查止于复用上界；他线程锁事件禁借用；三证才升格；GC 同窗只报共现不报因果。GD-P25 × GD-S07 实测 rows 349 ⇒ `acceptance/WP-P6-012/` |
| WP-P3-010 线程关系模型（补账） | `domain/src/lock.rs` 的 `WaitGraphNode` / `WaitEdge` / `WaitForGraph` + `analysis-thread/src/wait_graph.rs`；存储三表表名由 `table_names_are_the_three_declared_by_the_spec` 钉住；往返证明缺失字段不被默认值填零 ⇒ `acceptance/WP-P3-010/` |
| WP-P3-011 死锁候选检测（补账） | `analysis-thread/tests/deadlock.rs` 14 例：11 份 dump 与 **7 个 mode 分支**全覆盖（计划字面 6 种，以代码为准 ⇒ PD-25）、与 JVM 自述 **11/11 一致**、假阳性出 0 环、单快照不升格确认、重入自等不成边 ⇒ `acceptance/WP-P3-011/` |

跨包件：Stage 6.1 CLI **九条新命令**（`crates/app-cli/tests/thread_lock_trace.rs` 13 例黑盒，与 golden 逐数字对账）+ Stage 6.2 报告三节（`application/src/report/{thread,lock,trace}.rs` 共 12 例，JSON + Markdown 含三条免责段前置）+ `thread_service.rs` / `lock_service.rs` / `trace_service.rs` + 架构守护 11 例（roster 28）+ fuzz 第 6 目标，归属见矩阵 **§3.7** 对应行。

## 3. PoC 与裁定

| PoC | 判定 | 依据 |
|---|---|---|
| **POC-12**（OTLP 离线接入 + Trace 跨源关联，`JPA-09-004 §15`） | **PASS_WITH_LIMITATIONS**（`25-poc-12` rc=2 计通过 + `25b-poc-12-selftest` rc=0 防空跑） | 四臂逐数一致（180 Span / 722 未知字段 / 两编码 + 两份 pb 同 digest `4cad6d4a85118f4a`）；§15.5 五条件未达 **0**（242 组重叠 → 0 条边、6 组池复用负样本 → 0 条误归属）；**限制 8 条**全部指回一个实测零值或缺段（报告 §12） |
| **POC-11 §14.3 三项补验**（封锁点 ④） | **V1~V5 5/5 PASS**（补章 §17，探针并入 `18-poc-11` 判据） | 多快照时序 / pinning 下界 / 容器组合语义三项均从「留 P6」变已验；身份双路径两侧都有用例 |
| POC-01 / 02 / 06 / 07 / 08 / 15 | 沿用既有判定，本轮**整轮重跑**（`09/10/11/12/17/19` 六步 rc=0） | `--baseline` 使 `13-baseline` 转 PASS；`14-console-sync` PASS 表明 PoC 原始件与报告口径同步 |
| POC-05 / 10 / 16 侧 | **PASS(CONDITIONAL) 沿用** | `21/21b/22/22b` 四步本轮复跑保持 rc=2 判定表成立，限制披露不变（P4 D-44 同款）；`16-poc-03` 同 P5 保持 CONDITIONAL |
| ADR | **本轮不新建 ADR** | P6 的四个关键决策全部落在入口文档 §0 裁定（O1~O4）与 `JPA-03-009 §18.2` 回写段，无新增跨系统选型；P5 ADR-007 的存储分工由三条新 EntityMapping 沿用 |

## 4. M6 出口条件判定表（对照计划 Summary 与 `JPA-09-005 §4.7`）

| 出口条件 | 判定 | 证据 |
|---|---|---|
| 12 个 WP 全部交付 + P3 遗留 010/011 补账 | **满足（库能力侧）** | §2 十四行 ACCEPTED；台账 14 行 |
| `parser-otel` 两编码双臂与 GD-P25 逐数字 | **满足** | 104 例 + `otlp-census.py` 独立清单器双臂同数 + 字段号表三处钉桩（R-63） |
| 11 份 dump / 7 mode 与 JVM 自述 11/11 一致 | **满足** | `deadlock.rs` 14 例 + `POC-11-deadlock-modes-11-dumps.yaml`（golden 记 7 mode / 11 快照，含 `mode_count_discrepancy` 块） |
| 池复用不跨请求误归属（负例）+ 孤儿 parent 不造虚拟根 + 重叠 ≠ 调用 | **满足** | WP-P6-007 / 008 / 010 / 011 四包的机械可检断言（`overlap_has_no_construction_path_at_all`、`the_two_fabrication_gates_are_const_false`）+ `guardrails.rs` 12 例 |
| 已观测 / 推断分区 + 无法关联者保持 `unlinked` | **满足** | `jvm_link.rs` 15 例四桶分立 + GD-P20 ghost-thread 负样本未破 |
| CLI 九条命令出口 + 报告三节含三条免责段 | **满足** | §2 跨包件；`thread_lock_trace.rs` 13 例黑盒；`report/{thread,lock,trace}.rs` 12 例 |
| 架构守护从 10 例扩至成员 / 禁边逐条命中新包（**必须实跑命中**） | **满足** | `architecture_guard` 11 例（roster 28 集合相等 + 新包禁边 + 置信度词汇唯一归属）；`jpa_data_format` lib 12 例守门面第 6 位 |
| 门禁 `--offline --fuzz --baseline` 全绿 **30 步** | **满足** | §1 唯一权威门禁轮行（结论=PASS / FRESH / `15-redact-scan=PASS`） |
| fuzz 第 6 目标 + 语料 + 基线文档 | **满足** | `P6-Fuzz-基线.md`；语料 124 条；`FUZZ_TARGETS` 集合相等断言进门禁；本轮**零新崩溃**（§5.2） |
| 关联查询与图构建走既有预算杠杆、超预算显式声明 Partial | **满足（口径与杠杆侧）** | `critical_path.rs` 的 pair 预算、`wait_graph.rs` / `graph.rs` 的预算检查（空图也过）、CLI 的 `PARTIAL` + `confidence_limit`；**实测曲线未做** ⇒ §4.2 第 3 条 |
| desktop 线程 / Trace 页与统一关联工作区 | **不适用** | O1 冻结（§4.7 字面项，登记 **D-91**），属产品可见性轮 |
| OTLP Metrics / Logs 接入 | **不适用** | O1 冻结项，本轮显式 `Unsupported` 计数（**D-94**） |
| 版本 1.3.0 / M6 发布 | **不适用** | §1.1 裁定 C：M6 记为 0.5.0 之上的库能力增量，不对外发布 |

### 4.1 M6 结论

**PASS_WITH_LIMITATIONS（版本停在 `0.5.0`，不对外发布）**。判据：14 个工作包 ACCEPTED、30 步权威门禁 PASS 且 FRESH、六目标 fuzz 零新崩溃、四个入口封锁点全部解除并有复算式。限制五条：(1) 交付面是**库能力 + 离线接入**，Desktop 五页全 `Reserved`，CLI 可见而 GUI 不可读的不自洽**第三次扩大**（**D-91** / R-55）；(2) OTLP 只有 Trace 信号，Metrics / Logs 显式 Unsupported（**D-94**）；(3) 规模档实测未做——本轮性能列给的是口径与预算杠杆而不是吞吐基准（**D-90** 同族，§4.2 第 3 条）；(4) 跨域结论建立在**自产导出器夹具**上，非真实 OTel SDK 产物（**D-96** / R-57 / R-63 残留）；(5) 虚拟线程语义只有 JDK 21 双路径实测，JDK 25 臂不可测（**D-97** / R-60）。M6 ≠ 1.3.0 发布；「M6 达成」的完整语义须等 M3 收口轮宣布 1.0.0 并翻导航后才可主张。

### 4.2 未达成项（属下一轮，不得被读成本轮已完成）

1. **`collector-otel` 与一切在线 OTLP 接收**（gRPC / HTTP receiver）——随 P7 在线门禁（⇒ D-92）。
2. **OTLP Metrics / Logs 信号解码**——`JPA-02-009` 的本体与解析 WP 未排进 P6（⇒ D-94）。
3. **产品侧规模实测基准**（`resource_budget.rs` + `scripts/baseline.sh` 接线在 thread/lock/trace 三包）——沿用 P5 **D-90**，本轮未新建。
4. **Desktop nav 翻转与统一关联工作区**——§4.7 DoD 两项，随 M3 收口轮（⇒ D-91 / R-55）。
5. **真实 OTel SDK 产物上的复跑**——报告 D9 已定纪律「只换夹具不换阈值」，需调阈值才过即判 FAIL（⇒ R-57）。

## 5. 偏差（本轮新开 D-100 / D-101 / D-102 / D-103；D-91~D-99 已在入口文档登记）

| # | 偏差 | 处置 |
|---|---|---|
| **D-100** | **跨快照聚合的下界重复计数**：`SNAPSHOT_INTERVAL_INFERRED` 的等待时长下界是**按等待事件逐条赋间隔**的，同一「A 等 B」关系在 k 份快照出现即贡献 k 次——GD-S07 双臂实测 **16 条记录 / 8 个不同等待关系 / 208 s = 16 × 13 s**。计划与规范只要求「四口径不合并」，未规定跨快照的**关系维度去重**，因此照字面实现会得出「16 条关系」的读法 | 不静默修正、不隐藏：应用层新增 `LockContentionSummary::distinct_relations_in_stats` 并在报告 `notes` 披露倍数；CLI 黑盒钉住该字段（单快照 0、双臂 8）；WP-P6-005 判 **ACCEPTED（带披露）**。风险 **R-65** 跟踪，解锁条件是接入真实多快照序列 |
| **D-101** | **计划口径的字段名与实现名不符**：plan「风险与降级」表第 4 行与本清单沿用的 `unsupported_field_count` / `unsupported_signal_count` **在代码里不存在**（`grep -rn` 全仓 `.rs` 为 0 命中）。实现按语义拆成三个字段级名 + 一个方法：`unknown_field_count`、`unsupported_value_count`、`unsupported_kind_spans`、`SignalCounts::unsupported_total()` | 一律以代码为准就地回写，**不改实现去迁就文档**：`JPA-03-009 §18.2` 回写段、矩阵 §3.7 两处、入口文档 §3.1 / §5 D-94 / §7 R-59 三处、风险表 R-59 行、POC-12 报告 §13 / §16 两处——**5 份文档共 7 行仍含旧措辞且每行已就地标注实现真名**，旧说法不静默删除供追溯 |
| **D-102** | **计划 §Stage 2 的「关联三元组必须复用 `crates/query/src/correlation.rs` 既有类型」在 P6 的包结构下不可照字面执行**：计划 §Stage 1 的依赖表把 `analysis-thread` / `analysis-lock` / `analysis-trace` 的允许依赖限定为 `jpa-kernel` + `jpa-domain`，而 `query` 位于分析层之上——真去 `use jpa_query::correlation::…` 就是跨层违规，`architecture_guard` 的 analysis 禁边断言会直接判红 | **按意图落地而非按字面**，且不改实现去迁就文档（与 D-101 同方向）：唯一数据契约由 `kernel::{Confidence, ConfidenceLevel}`（类型唯一定义地，`query/correlation.rs:54` 自己也从 `jpa_kernel` import 它们）+ `domain::relation::CorrelationMetadata`（三元组载体，`:359`）承担，`query::correlation` 保留为上层消费面与 `confidence_ceiling` 唯一出处；`analysis-trace/src/lib.rs:15` 写明该口径，守护失败提示同样是「只许复用 `jpa_kernel::Confidence` / `jpa_domain::relation::CorrelationMetadata`」。**计划要求原样成立的部分**：差分入口仍消费 `profile.rs` 的 `ComparabilityVerdict`，`domain` 的 verdict 集合相等断言钉住 `{ComparabilityVerdict, CauseVerdict}` 不增。已就地回写 **7** 处旧口径（本清单 O7、矩阵 §3.7 两行、风险表 R-61、入口文档 §3.4、`acceptance/WP-P6-012`、**台账 `JPA-P1-工作包台账.csv:71` 的 WP-P6-012 行**）|
| **D-103** | **计划 §Stage 0.1 要求的「风险表 **R-12** 状态从「开放」转「已闭环」」照字面执行会失实**：R-12 那一行同时挂两个规范缺项——**GAP-1**（`JPA-04-007`，本轮补齐）与 **GAP-2**（`JPA-07-009`，原计划时点「P2 结束前」已逾期 P3/P4/P5 三个里程碑且不在 P6 范围）。只补半边就宣布整行闭环，等于让风险表少记一个仍开的缺项 | **不改风险行结构去凑计划的那个词**：整行状态写 **部分闭环（2026-12-03，P6 Stage 0.1）**，并在同一格内分列「已关闭的半边」（GAP-1 补齐 → 矩阵 §4 第 3 条门禁解除 → WP-P6-004~006 转 READY 且三包全 ACCEPTED）与「仍开的半边」（GAP-2 逾期、该行由 T1 降 T2）。证据：`JPA-P0-技术风险登记表.md:21` + 矩阵 §4 第 3 条原文 + 入口文档 §2 的 G1 行。**追加（2026-12-04，P7 Stage 0.1）：本条就此闭环**——GAP-2 的半边由 **P7 Stage 0.1** 补齐（`docs/JPA-07-009 测试与质量保障规范.md`），风险表 R-12 整行已转「已闭环」，故 D-103 登记的「只补半边故不得宣布整行闭环」这一口径偏离**已不复存在**；本行历史判定文字不改写，只作追加（`JPA-07-009 §13` 的历史迁移纪律以本节为示例） |
| （沿用 D-91 / D-92 / D-93 / D-94） | 版本与可见性冻结、不建 `collector-otel`、OTLP 自研解码（规范回写本轮已落）、Metrics / Logs 显式 Unsupported | 入口文档 §5；本清单 §0 O1~O4 |
| （沿用 D-98 / D-99） | POC-12 首轮 pb 臂非规范编码（已修四处重采重跑）；GD-P25 的 `tid_inferred_spans` 行级清单曾无来源（已补 `--tid-rows`） | 入口文档 §5 + 风险表 R-63 / R-64 |

### 5.1 门禁轮记录（权威轮前的一次作废，全程如实）

1. **作废轮** `docs/reports/evidence/20261203T154532Z/`（**保留不删**，已登记 `evidence/index.md` 为 FAIL）：30 步中 29 步绿，唯一红项 **`06-poc-fmt=FAIL(rc=1)`**——`poc/poc-12-trace/tests/otlp_field_table.rs` 三处 `assert_eq!` 折行不合 poc workspace 的 rustfmt。**该轮其余步数（含 04-test / 08-poc-test / 20-fuzz-smoke / 15-redact-scan）全部有效**，本清单 §1 的数字不取自它：按「唯一权威轮」纪律整轮重跑。
2. **根因不是代码，是脚本口径**：`scripts/verify-increment.sh:61` 的 fmt 臂只跑 `cargo fmt --all -- --check`（主 workspace），**poc workspace 的 fmt 从未被 P6R1~P6R5 任何一次增量复验覆盖**，于是每次单 commit 都「绿着」把问题推到门禁轮。这是 P5 **PD-19**（单包绿 ≠ 全 workspace 绿）的**同族第三次命中**，且比 P5 更隐蔽——P5 漏的是包维度，本轮漏的是 workspace 维度 ⇒ **PD-29**。
3. **权威轮** `docs/reports/evidence/20261203T161148Z/`：修 fmt 后**整轮重跑**（16:11:48Z 启动 → 16:33:12Z 归档完成，约 21 分钟），**30 步全部通过（24 PASS + 6 PASS(CONDITIONAL)，无 FAIL / 无 SKIPPED）**（`06-poc-fmt=PASS`），时效三行 + `src_digest` 判 **FRESH**、`结论=PASS`。作废轮目录保留是为了让 PD-29 的证据可查，不违背「唯一权威」——权威轮是数字出处，作废轮只是失败记录。
4. **重跑揭出一个比 PD-29 更隐蔽的事实**：作废轮与权威轮的 `src_digest` **是同一个值** `1d2fad64457ec8f7`——`scripts/quality-gate.sh:169` 的 `code_files()` 只收 `-path '*/src/*'` 的 `.rs`，而本轮修的 `poc/poc-12-trace/tests/otlp_field_table.rs` 在 `tests/` 下。**内容哈希看不见 `tests/` 的改动**，所以「两轮 digest 相同」并不表示代码未变，而是摘要口径本身不覆盖它——时效自检拦不住这一类缺陷（写进 §7 PD-29 的教训）。

### 5.2 fuzz 真发现处置记录（本轮零新崩溃）

P5 的 `parse_thread_dump` 挖出过一条真 panic（`grammar.rs:1000` 切片 `[1..0]`）；**P6 六目标零新崩溃**（`artifacts` 差集 0、三轮加长复跑 `deadly=0`）。因此本轮闭环**不新增回归用例与种子**，改为证明「三件在位 + 预言机不是空转」：(1) 受控注入 panic 到 `jpa_fuzz::drive` ⇒ rc=1 + `panicked at src/lib.rs:27:39` + deadly signal + 现场 31 B；(2) 回滚后 `lib.rs diff` 0 行；(3) 语料幂等（`bash fuzz/seed-corpus.sh` 124 条、`git diff` 空）。**「零崩溃」只有在反证之后才有意义**——与 P5 D-96 同型纪律。另：Stage 3 的一次 `parse_otel` 冒烟直跑 `cargo fuzz run` 污染了入库语料（27 → 865 文件），已按 `git clean` 复原并登记 **PD-27**（入口文档）。

### 5.3 自审命中（清单定稿核对中命中九处，全部回代码 / 回原文复算后就地改）

1. **风险表 R-57 的 digest 是重采前旧值**：该行写 `ca0cd4b35279a858`，而 Stage 0.5 重采后权威值是 `4cad6d4a85118f4a`（入口文档 D-98 已记两值关系）——**同一数字在四份文档里已刷新、唯独风险表漏改**；同处原写「三臂」也按 PD-24 更正为四臂。已改，判定不变。
2. **台账 `WP-P3-011` 行写「6 种 Deadlock mode」**：`grep -c 'case "' poc/poc-11-analysis/java/Deadlock.java` 实测 **7**，正是入口文档 **PD-25** 立的那条纪律（分母必须来自代码）在本轮自家台账里的第二次命中。已按代码改行并保留「计划字面 6 / 代码 7」的对照说明。
3. **CLI 命令数在交接口径里被写成「八条」**：`crates/app-cli/src/main.rs` 的枚举实测 **9** 条（`ThreadCommand` 4 + `LockCommand` 2 + `TraceCommand` 3，见 `:1442-1490` 的分派三处）。本清单统一写九条，§4 判定表行同步改。
4. **矩阵 §3.7 的两个用例名一度是拟名**：初稿写 `unsupported_field_count` 一类计划口径名与一处 `R-12` 误引（该风险的 SDK 披露项是 **R-57**，R-12 是规范缺项）——按 §4 第 6 条的机械核验件逐项回代码改正。
5. **定稿轮把验收 README 里的两个不可 grep 名字抓了出来**（第 5 处）：`WP-P3-011` 写的「环枚举受 `cycle_budget` 限制」——`grep -rn cycle_budget crates` 只命中测试名 `cycle_budget_is_declared_not_silently_truncated`，真接口是 `GraphInput.max_depth` + `traversal_budget_is_valid()`；`WP-P6-012` 写的「Stage 5 的 `tid_inferred` 定论」——`grep -rn tid_inferred crates` 为 **0 命中**，真名是 golden 键 `tid_inferred_spans` / `thread.inferred` 桶 / 常量 `LABEL_THREAD_ID_INFERRED`。两处已按真名重写。
6. **计划 Summary 的 `EntityMapping` 基线数差 1**：计划写「实现 20 → 23」，而 `git grep -c 'impl EntityMapping for ' ce34bb1 -- crates/data-access/src` 实测 **21**（`entity_store.rs` 18 + `entity_store/hprof.rs` 3），本轮新增 `entity_store/lock.rs` 三条后是 **24**。错源是 `JPA-P5-执行状态与剩余工作.md:114` 写的「20（17+3）」——**P5 自己就少数了一条**（`git grep -c 'impl EntityMapping for ' 7e50c2f -- crates/data-access/src` 在该 commit 上已是 21，即 P5 的 Stage 3 快照本身就少数一条，不是时点错配），计划照抄了那个旧值。这是 **PD-25**（分母必须来自代码）在本轮自家文档里的第三次命中；已按代码改 O7 与 §1 新增行，并保留「计划字面 20 → 23 / 实测 21 → 24」的对照（**不回改 P5 历史件的那一行**，只在彼处加指针，避免破坏「证据与命令输出同源」的旧记录）。
7. **「置信度强制复用 `query::correlation`」七处口径与包结构冲突**：首轮 `grep -rn 'query::correlation' docs/reports --include='*.md'` 命中 6 处（本清单 O7、矩阵 §3.7 两行、风险表 R-61、入口文档 §3.4、`acceptance/WP-P6-012/README.md`），而实现里类型的唯一定义地在 `crates/kernel`、三元组载体在 `crates/domain/src/relation.rs`——三个 analysis 包依赖 `query` 会直接踩计划 §Stage 1 的依赖表与守护禁边。已按代码真名就地改写并新开 **D-102** 说清「字面不可执行、意图已兑现」（处置方向同 D-101：**改文档不改实现**）。**改写后不限定文件类型重跑 grep，又翻出台账 CSV 的第 7 处**（`JPA-P1-工作包台账.csv:71` 的 WP-P6-012 行把「强制复用 `query::correlation`」写成了验收依据）——上一轮之所以漏，是因为 grep 命令加了 `--include='*.md'`：**口径清理的 grep 不得预先限定文件类型**（同族于 PD-25 的「分母必须来自代码」）
8. **本清单自己的 WP-P6-007 行把一个字段名写成了半截**（第 8 处，正是「把清单本体也纳入核验」这一动作抓出来的）：行内写 `reuse_worker`，而代码里的真名是 `AsyncContextReport::reuse_worker_count`（`async_context.rs:193`）——半截名全仓 grep 不中。同时该行的 **12** 此前只有结论没有来源：本轮按 `reuse_groups` 的定义（`jpa.thread` 非空、且该 worker 上 distinct traceId 数 > 1）**直接对入库夹具 `tests/fixtures/trace/GD-P25-jdk21-otlp-json-spans/raw/otlp-trace.json` 重算**，180 Span / 19 个 worker 中 **12 个满足**（`biz-pool-0` 18 / `housekeeping-0` 39 / `fjp-worker-0` 6 / `http-worker-0~3` 5-5-4-4 / `lock-contender-0` 8 / `main` 6 / `mq-consumer-0` 6 / `other-pool-0~1` 4-3）⇒ 数字为真、标识符为假，已改行并在 `acceptance/WP-P6-007/README.md` 的 golden 对账行补上该复算口径（PD-25 同族：数字要带可重算的分母）。
9. **逐条终审计翻出最后一处未登记的计划字面偏离**（第 9 处）：plan §Stage 0.1 要求风险表 **R-12** 的状态转「已闭环」，而那一行同时挂两个规范缺项——**GAP-1**（`JPA-04-007`，本轮补齐）与 **GAP-2**（`JPA-07-009`，不在 P6 范围且已逾期）。只补半边就宣布整行闭环，等于让风险表少记一个仍开的缺项 ⇒ 已就地新开 **D-103**（§5 表内）并把三处口径对齐（风险表 R-12 行括注、入口文档 §2 的 G1 行、本清单 §5）。处置方向同 **D-101：改文档不改实现**。同一动作也暴露了**审计命令自己的缺陷**：终审计脚本初版 17 项 FAIL、二版 6 项、三版 1 项，逐条回代码证实**全部是正则与路径写错**（`[test]` 被当字符类、`grep -RE` 里用 `\|` 当或、把 `String[]` 交给正则、`fuzz/corpus/otlp` 实为 `parse_otel`、`grep -RE` 漏文件操作数导致递归扫 `.` 并无视 stdin 而挂起）——**审计件的可信度上限就是审计命令的正确性**，故本清单只保留改准后全 PASS 的那一版，且每项都能手工复算（PD-25 同族第四次命中）。第四版又把三条**本来等于没断言**的检查改硬（`evidence` 非空护栏改为点名真用例、`entity_store` 那条原本用的分支是必然存在的 `#[test]`、verify.sh --index 原本只核「清单里提到了这个脚本」）——改硬后仍 **0 FAIL**，109 项全 PASS。**追加（2026-12-04，P7 Stage 0.1）**：本条所指的 **GAP-2**（`JPA-07-009`）已由 **P7 Stage 0.1** 补齐，**D-103 就此闭环**——风险表 R-12 整行转「已闭环」、追溯矩阵 §4 第 5 条的「临时以 JPA-09-005 §7 为准」同步解除；判定与逐出口同步见 `docs/reports/JPA-P7-入口门禁判定与合规偏差.md` §2。**本轮 P6 的历史判定（含「D-103 成立」与「部分闭环」的当时正确性）不因此被改写**，只在本条末尾追加事实。

**机械核验件的定稿结果**（首次归档 `POST-DOCS-VERIFY-P6R6-doc-name-check.txt`，§5.3 九处修正 + D-103 文本入库后重跑件 `POST-DOCS-VERIFY-P6R7-doc-name-check.txt`，两件口径一致；生成件 `.scratch/p6-doc-name-check.py`）：**16 份文档**（14 README + 矩阵 §3.7 段 + **本清单本体**——第 16 份是定稿轮追加的，§5.3 第 8 条即由它抓出）反引号内 **392 个用例名全部 grep 到 `fn` 定义**，**0 项未能归因**（rc 0）；另有 **20 个「非用例标识符」逐条回代码证实**并在归档件里留痕（结构体字段 8——含 D-101 的实现真名 `unknown_field_count`、/ golden 键 4、/ fuzz 目标名 3、/ 文档里**刻意引为不存在**的旧措辞 4（`unsupported_signal_count` / `cycle_budget` / `tid_inferred` / `reuse_worker`）、/ 重采前 digest 值 1）——不允许被脚本静吞。教训与 PD-21 同族：**任何反引号内的标识符必须回 grep，不得由口径推名；文档也不能只核验收件不核自己**。

## 6. 证据索引

| 证据 | 路径 |
|---|---|
| 唯一权威门禁轮（30 步） | `docs/reports/evidence/20261203T161148Z/`（30 份 step log + `summary.txt` + `index.md` + `counts-1.2.txt` + `baseline/` 三份 CSV 快照） |
| 作废轮（`06-poc-fmt` FAIL） | `docs/reports/evidence/20261203T154532Z/`（保留供 PD-29 追溯，**不是数字出处**） |
| 定稿后检查件（生成件住 `.scratch/`，输出已归档） | `POST-DOCS-VERIFY-P6R7.txt`（§5.3 第 1~8 条修正后的收尾增量：主 2 330 / 120 / 5 / 0、poc 484 / 42 / 5 / 0、六臂全 PASS、FRESH、EQUIVALENT、rc 0；同前缀 `-poc-{fmt,clippy,test}.log` 三件；该件首行写的 `HEAD：6f3eeab` 是 **amend 前**的哈希——O8 要求 6.3~6.7 合成单一 commit，本轮修正以 `git commit --amend` 并入，故那个哈希不再存在于历史——预期行为、不是证据丢失，入库后的真实终态以 `git log --oneline -1` 为准）· `POST-DOCS-VERIFY-P6R6-percrate-count.txt`（逐 crate 项数闭合：93 binary 行求和 = 2 330）· `POST-DOCS-VERIFY-P6R6-golden-source-check.txt`（291 项逐键 diff / 0 不一致 / 11-11 agree / 20 份可解析）· `POST-DOCS-VERIFY-P6R6-doc-name-check.txt`（**16 份文档**：**392** 例名命中 `fn` + **20** 项非用例标识符已证 + 0 未归因，rc=0）· `POST-DOCS-VERIFY-P6R7-doc-name-check.txt`（§5.3 第 9 条与 D-103 文本写入后的重跑，同一口径 16 / 392 / 20 / 0，rc=0——数字未变即证实那两处新增反引号内容不引入新的不可归因标识符） |
| 逐条完成度终审计（只读） | `POST-DOCS-VERIFY-P6R7-final-audit.txt`（生成件 `.scratch/p6-final-audit.sh`）：**109 项 PASS=109 / FAIL=0**，按 plan 的 Stage 0~6 + Assumptions 分组，每项打印「期望 / 实测」可手工复算；§Stage 0.1 的 R-12 项期望按 **D-103** 的部分闭户口径写，不用计划字面的「已闭环」（本件与 `POST-DOCS-VERIFY-P6R7-doc-name-check.txt` / `-verify-index.txt` 件头的 `HEAD` 均因「先跑检查、后 `--amend` 并入」而停在 amend 前哈希，口径同上一行对 `6f3eeab` 的说明，不是证据丢失） |
| Fuzz 基线报告 | `docs/reports/fuzz/P6-Fuzz-基线.md`（会话 `fuzz/sessions/20261203-232350-p6-baseline/` 与 `.scratch/` 驱动件不入库） |
| 验收证据（八节 × 14） | `docs/reports/acceptance/WP-P6-001~012/README.md` + `WP-P3-010/` + `WP-P3-011/` |
| 入口判定与四条裁定 | `docs/reports/JPA-P6-入口门禁判定与合规偏差.md`（D-91~D-99 / PD-20~PD-28 / R-56~R-64） |
| 台账 / 矩阵 / 风险 | `docs/reports/JPA-P1-工作包台账.csv`（P6 十二行 + P3 补账两行）· `docs/reports/JPA-P0-003-追溯矩阵.md` **§3.7** · `docs/reports/JPA-P0-技术风险登记表.md`（主表 65 行，R-56~R-65） |
| 规范回写 | `docs/JPA-03-009 OpenTelemetry 集成规范.md` §18.2「本仓库的实施口径」段（D-93 的兑现）· `docs/JPA-04-007 线程与锁分析规范.md`（GAP-1 补齐定稿面） |
| PoC 报告与原始件 | `poc/reports/POC-12-实验报告.md` §15 / §16 / §17 + `poc/reports/POC-11-实验报告.md` §17 + `poc/reports/data/POC-12-*` |
| 独立清单器与夹具自校验 | `tests/fixtures/scripts/otlp-census.py`（含 `--tid-rows`）· `tests/fixtures/scripts/waitgraph-census.py` · `bash tests/fixtures/scripts/verify.sh --index`——**收尾轮实跑复验**：`POST-DOCS-VERIFY-P6R7-verify-index.txt`（**264 条断言全过 / 0 FAIL / rc 0**，含 GD-P25~29 五件新夹具；另有 4 行 INDEX + 0 行 meta 标 EXTERNAL 本机就位但未实校，按口径不得据此宣布验收完成） |
| 门禁脚本与增量校验 | `scripts/quality-gate.sh`（`FUZZ_TARGETS` 六目标 + 集合相等断言）· `scripts/verify-increment.sh`两轮：**P6R6**（验收文档定稿前）与 **P6R7**（§5.3 第 1~8 条修正之后；第 9 条与 D-103 是**纯文档改动**，不另开一轮——门禁的 `src_digest` 口径只含 `*/src/*.rs`，文档与验收件对它不可见，这也是 PD-29 已记的那层同族缺口），基线均取权威轮 `04-test.log`——两轮均 **`集合等价=EQUIVALENT` / `证据时效=FRESH` / rc 0**，两轮都是 PD-29 修补后的**六臂口径**（各有 `-poc-{fmt,clippy,test}.log` 三件），而 P6R0~P6R5 只有主 workspace 三臂——那正是 PD-29 的原始缺口 |

## 7. 纪律偏差（本轮新开 PD-29 / PD-30；PD-20~PD-28 已在入口文档登记）

| # | 纪律偏差 | 教训 |
|---|---|---|
| **PD-29** | **增量复验脚本不覆盖 poc workspace 的 fmt 臂**：`scripts/verify-increment.sh:61` 只有 `cargo fmt --all -- --check`（根 workspace），而门禁有独立的 `06-poc-fmt` 步——于是 P6R1~P6R5 五轮增量全绿、六次单 commit 全部「合规」，缺陷却在权威门禁轮才暴露，直接作废一轮 | **自验命令必须与门禁步一一对应**，不是「跑过 fmt」而是「跑过每一步 fmt」。落地口径：门禁有 N 个检查步，增量脚本就得有 N 个等价臂（poc workspace 的 fmt / clippy 与主 workspace 是两个独立图，缺一个臂就等于没有那道门）。这是 P5 **PD-19**（单包绿 ≠ 全 workspace 绿）的同族第三次命中，本轮新增的形态是「**workspace 维度**的漏臂」。**已命中即修**：`scripts/verify-increment.sh` 新增 3b 段——与门禁 `06-poc-fmt` / `07-poc-clippy` / `08-poc-test` **逐字同命令**的三臂（产出 `POST-DOCS-VERIFY-<TAG>-poc-{fmt,clippy,test}.log`），退出码改为「主与 poc 两臂取与」（fmt 红仍 2 / clippy 红仍 3 / test 红仍 4，不另开号），poc 侧同样跑 §1.2 四式并把总量写进汇总件；`bash -n` 在 macOS 自带 bash 3.2.57 下通过。**另记一层同族缺口**（§5.1 第 4 条）：门禁的 `src_digest` 口径只含 `*/src/*.rs`，`tests/` 的改动对它不可见——**时效自检不是这道漏的兜底**，真正的兜底只能是逐臂命令。 |
| **PD-30** | **golden YAML 的合法性从未被机械校验**：三份 `tests/golden/thread/*.yaml` 的 `cycles_detail` 把「逐跳序列」与 `closes_back_to:` 映射写在同一个键下——**这不是合法 YAML**。它能在 P4~P6 所有轮次里全绿，因为消费方（`deadlock.rs` / census 脚本）做的是**文本级**取值，而 `verify.sh` 只跑结构断言，没有任何一步 `yaml.safe_load` 过全库 golden。首次机械解析（`.scratch/p6-golden-source-check.py`）即翻出这一族畸形 | **golden 的「可读」不等于「合法」**：只要有一个键的读取走文本裁剪而不是解析器，格式错误就落在无人区。新纪律：每轮权威轮必须跑一次「全库 golden 可被 YAML 解析 + 块级键路径存在」的机械校验（本轮已建，转 P7 起常驻）；本轮修法是把清单嵌套进 `hops:` 并把来源命令与口径说明保留在同一块，不改任何数值 |

**既有纪律的复命中**（不新开号）：**PD-21**（引用规范条款必须取原文行号）在 §5.3 第 3 条以「命令数八 vs 九」的形式再命中一次；**PD-11**（CJK 上下文的字符串匹配一律以文件工具读到的字节为准）本轮命中五处笔误（`跳/跟` 代 `跨`、`风顸` 代「风险表」、误插「四处回写」计数、`搜迁` 代「搬迁」、`以只有` 多一个「以」），均在写入后立即回读原文 + 精确替换修复；同时坐实一条反向教训：**终端回显里的宽字符间距不可信**——本轮 grep 输出把 `GD-003 第二夹具` 显示成「第 二夹具」，靠 `python3` 逐字比对才证实文件字节无空格（属 PD-11 的显示侧分支，不是真笔误）。

## 8. 本轮没有做、不得被读成已做的事

1. **`collector-otel` 与一切在线 OTLP 接收（gRPC / HTTP receiver）未启动**（O4 ⇒ D-92）——本轮只有离线夹具解析面，属 P7 在线门禁。
2. **OTLP Metrics / Logs 信号解码未做**（O1 冻结项）——库内以 `SignalCounts::unsupported_total()` + issue 码 `otlp_issue::SIGNAL_UNSUPPORTED` 点名计数，不是静默丢弃，但也不是能力。
3. **产品导航未翻转**：`nav.rs` 与 `View` 未扩项，thread / lock / trace 三节只有库能力 + CLI 出口，Desktop 无对应页（同 P4 D-61 / P5 R-55 口径，⇒ D-91）。
4. **无真实 OTel SDK 导出件**：OTLP 双臂来自 POC-12 自产导出器（`poc-12-trace`），报告 §12 限制 8 与风险表 R-57 均显式披露；四臂 / 三方对齐削弱同源自证，**不等于**「真实 SDK 会这么发」。
5. **锁竞争与生命周期的规模档实测未做**（P5 D-90 同族）：本轮性能列给的是口径、预算杠杆与 Partial 声明，不是吞吐曲线；「超预算三态」只在构造面与 CLI 黑盒上验过。
6. **`analysis-lock` 没有 `tests/` 目录**：32 例全在 lib 内，跨快照口径的对账由 `app-cli/tests/thread_lock_trace.rs` 黑盒承担——不得据此声称锁侧已有独立集成测试面。
7. **`application` 侧三个 service 没有直接单测**：`thread_service.rs` / `lock_service.rs` / `trace_service.rs` 的 `#[test]` 计数为 **0**（与 P4 `cpu_service.rs` 同型限制），能力由 CLI 与报告间接覆盖。
8. **未新建 ADR、未新建并行断言面**：O6 沿用单线程确定序，P4 D-57 / P5 D-90 的并行缺口原样保留，P6 不吸收、不宣布解除。
