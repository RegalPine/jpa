# JPA-P4 首轮交付物清单（CPU 与方法分析 / 库能力全交付，版本停在 0.5.0）

依据 `JPA-09-005` §4.5（P4 目标 / 入口条件 / 交付物 / 出口条件）与 §6（里程碑判定标准）；工作包定义 `JPA-09-002` §9（`JPA-WP-P4-001~012`）；证据闸门 `JPA-09-002` §16.2 / §16.3；判定用语取自 `JPA-09-001` §16.5。入口门禁的逐条判定与三条架构裁定住在 `docs/reports/JPA-P4-入口门禁判定与合规偏差.md`（本文件下称**入口文档**），本文件是 **P4 首轮的出口证据与易变数唯一权威**。

## 0. 已裁定口径

| # | 口径 | 内容 |
|---|---|---|
| O1 | **本轮边界** | 交付 P4 的**库能力全链**（新 4 crate + 解析 + 聚合 + 方法分析 + 可视化数据模型 + 离屏渲染 + CLI 出口 + 最小报告 + Fuzz 第 4 目标）；**产品可见性侧冻结**：不翻 `nav.rs` 的 CPU 页、不 bump 版本。冻结清单与失效条件见入口文档 §2 裁定 §1 的四行表 |
| O2 | **版本口径（⇒ §1.1）** | `Cargo.toml:13` 保持 **`0.5.0`**；**本轮不宣布 1.0.0、不 bump 1.1.0**。理由与解锁条件写在 §1.1，是计划 §6.5 要求的显式裁定落盘处 |
| O3 | **crate 粒度** | 新建 `parser-profile` / `analysis-cpu` / `analysis-method` / `visualization` 四 crate（workspace 17 → **21**）；**不建 `analysis-core`**（入口文档裁定 §3：无第二消费者即投机抽象，共享一律走 `domain` 类型） |
| O4 | **零新增外部依赖** | 四 crate 的依赖块只有 `jpa-kernel` / `jpa-domain` / `jpa-parser-core` / `serde` / `sha2`，**不引 rayon**（虽在离线缓存内），并行留待 application 层用 `task::CpuPool`；`--offline` 全程成立 |
| O5 | **PoC 判定诚实性** | POC-05 / POC-10 判 **CONDITIONAL**（rc=2，门禁计通过），**不写成 PASS**；限制同时落判定表、console、JSON 三处（入口文档裁定 §2，先例 P3 **D-44**） |
| O6 | **并行度** | 本轮分析出口**单线程**（⇒ D-57）；计划要求的「默认并行度改 `min(4, 逻辑核/2)`、绝不沿用 `available_parallelism()`」**未向 `ConcurrencyLimits::default()` 提交修订**（⇒ D-58）——不用文档假装这条已做 |
| O7 | **domain 是唯一语义真相** | 可加性（`SampleWeight::summable_with` / `AggregationContext::may_sum_with`）、身份可采信（`MethodIdentity::is_admissible()`，`domain/src/method.rs:118`）、口径文案（`ProfileMetric::caveat()`）全部转引 domain，分析层**不新建第二处 `WeightSemantics` 定义**（验收方式见 §4「重复建模」行） |
| O8 | **提交授权** | 计划要求「Stage 1 一个可回退 commit」与 P3 **PD-1**「一个 Stage 一个 commit」，本轮**均未执行 commit**：HEAD 仍是 P3 的 `f35bc41`，**242** 项变更全部 `git add` 暂存而未提交（构成与「从 228 修正为 242」的原因见 §1「门禁轮的 Git 状态」行 ⇒ **PD-14**；未提交本身 ⇒ **D-69**，唯一原因是未获提交授权，不是遗漏） |
| O9 | **文档纪律** | 继承 P2 清单 §9.2 与 P3 清单 §7：易变数唯一权威在本文件 §1/§1.1；纯文档编辑不使已发布数字作废；证据是否覆盖当前代码以 **`src_digest` 内容哈希优先于 mtime** |
| O10 | **环境前提** | macOS arm64 单机、无网、**无 async-profiler 二进制**、无 Linux/Windows 实机、JDK 21.0.2；因此本轮所有运行时与兼容性结论只在单机成立（⇒ D-72，继承入口 D-P4-06 与 P3 D-44/R-40） |

## 1. 交付基线（易变数唯一权威）

| 项 | 值 | 证据 |
|---|---|---|
| **唯一权威门禁轮** | `docs/reports/evidence/20261202T054051Z/`：`scripts/quality-gate.sh --offline --fuzz`，**24 步 = 23 PASS + 1 SKIPPED**（`13-baseline` 需显式 `--baseline`；步名全集 `01..12` / `13-baseline` / `14` / `15` / `16..20` / `21` / `21b` / `22` / `22b`，复算式 `grep -cE '^[0-9]{2}[a-z]?-[a-z0-9-]+=(PASS|SKIPPED)' summary.txt` → 24 / 其中 SKIPPED 1；**首轮本节误写成「21 步 = 20 PASS」⇒ D-76**），含 `21-poc-05` / `21b` / `22-poc-10` / `22b` 四步均 **PASS(CONDITIONAL)**、`20-fuzz-smoke=PASS`（四目标）、`15-redact-scan=PASS`；时效三行 `latest_code_mtime=1796188448` / `archive_started=1796190051` / `src_digest=d81409ed2842dc58` → **`证据时效=FRESH`、`结论=PASS`** | 该轮 `summary.txt` + `index.md` |
| 门禁轮的 Git 状态 | HEAD = **`f35bc413d8e766f53cdd67593843407c1dcd60e6`**（main），起测时「工作树状态」= **155 个未提交变更**；本清单定稿时实测 **242** 项（复算式见本行右侧，输出实为 **174** 项 `A ` 已暂存新增 / **1** 项 `AM` 暂存后又改 / **66** 项 `M ` 已跟踪修改 / **1** 项 `MM`，`??` 为 **0**）。差额全部是门禁轮之后写的文档、验收件与证据件（⇒ O8 / **D-69**）。**该数早先记为 228，复算后修正**（收尾时又因 `.gitignore` 新增 `.qoder-tmp/` 一条规则而 +1，故定稿值为 **242**），且修正本身抖出两处与本文字相悖的事实：① 写下「`??` 为 0 / 全部已暂存」时，P4R2 的 **8** 份证据件其实还是 `??`（只有 `-CROSSCHECK-X86.log` 已暂存），已补 `git add`；② `.qoder-tmp/p4-targets.txt`（121 179 B 临时件）反而**已在 index**，已 `git rm --cached` 后删除（⇒ **PD-14**） | `summary.txt`「工作树状态」行；`git status --porcelain \| cut -c1-2 \| sort \| uniq -c` |
| 工具链 | rustc **1.99.1** (58cf8f9c3 2026-10-13) / cargo 1.99.1 / clippy 0.1.99，全程 `--offline` | 同轮 `summary.txt` 头部 |
| **测试总量（交付态）** | 主 workspace **1 843 passed / 95 个测试目标 / 5 ignored / 0 failed**；poc workspace **436 passed / 30 个测试目标 / 5 ignored / 0 failed**。按 §1.2 固定四式从同轮 `04-test.log` / `08-poc-test.log` 算出 | 同轮两份日志 |
| workspace 成员 | **21 个 crate**（P3 的 17 + `parser-profile` / `analysis-cpu` / `analysis-method` / `visualization`）；`Cargo.lock` 里 **21 个 `jpa-*` 包全部为 `0.5.0`**（非 0.5.0 者 0 个，无半 bump） | `summary.txt`「主 workspace」行；`Cargo.lock` 逐 `[[package]]` 校验 |
| poc 成员 | **10 个**（P3 的 8 + **`poc-05-profile`** / **`poc-10-flame`**） | `summary.txt`「poc 成员」行、`poc/Cargo.toml` |
| **体积（可复算）** | `git diff --numstat -M f35bc41 -- crates fuzz` 的非删除 `.rs` 新增行 = **35 665**（其中 `*/src/*` **25 546**、`*/tests/*` **10 088**）；四个新 crate 目录合计 **+25 587**、六个被改的稳定 crate（`application` / `app-cli` / `app-desktop` / `data-access` / `data-format` / `domain`）合计 **+10 137**。PoC 侧 `.rs` **+10 073**；`tests/`（夹具 + golden）文本 **+451** 行；`docs/` 文本 **+8 510** 行。rename 检测 `-M` 下命中 **0** 个（本轮无文件搬迁） | 上述 `git diff --numstat` 一条命令 |
| 夹具与 golden | `tests/fixtures/INDEX.csv` **52 行不变**（GD-P12 / GD-P13 两行由 `PLANNED` 改 **`COLLECTED`**（早先误写成 `VERIFIED / COLLECTED`；该文件另有 41 处 `VERIFIED`，两个词不等价 ⇒ §5.3 第五类），numstat **+2 / −2**）；新目录 `tests/fixtures/profile/GD-P12-jdk21-macos-aarch64-cpu/`（17 条栈 / 权重 385 / 深度 50）与 `GD-P13-jdk21-macos-aarch64-wall/`（7 条栈 / 2 350 ms）各带全字段 `meta.yaml`；期望表 `tests/golden/profile/GD-P12.yaml`（53 行）+ `GD-P13.yaml`（38 行）= **8.0 KB** | 入口文档 §Stage 0.1 行；`wc -l` / `du -sh` 实测 |
| 夹具自校验 | `bash tests/fixtures/scripts/verify.sh --index` → **断言 176 条全过 / rc 0**；全量 `bash tests/fixtures/scripts/verify.sh` → **断言 350 条 / rc 0** | 入口文档 §4（两条命令与读数） |
| **fuzz 基线** | **四目标**（新增 `parse_profile`）各实跑 **132~133 s**，exec **1 299 / 2 819 / 18 760 / 11 076**，**零新崩溃**；`parse_profile` 加长复跑 **241 s / 23 848 runs / cov 1483**（与 130 s 轮持平 ⇒ 覆盖饱和）；语料 54 → **76 条 / 1 788 492 B**（profile 22 条）；一次**受控注入 panic** 反证预言机有效（`rc=1` + `deadly signal` + crash 现场 31 B） | `docs/reports/fuzz/P4-Fuzz-基线.md` §0/§4/§5/§6；会话 `fuzz/sessions/20261202-131458/`、`20261202-133119-deep2/` |
| 磁盘读数（定稿实测） | 数据卷 **228 GiB 总 / 158 已用 / 49 可用（77%）**；`tests/fixtures` = **26 MB**。较 P3 清单 §1.1 记的「9 GiB / 96%」回升（P3 已登记该数会漂移 ⇒ D-49/R-37）——本轮未新增任何大文件，大规模场景复用**已入库**的 `GD-S02`（≥10 371 条 `jdk.ExecutionSample`） | `df -g .`；`du -sh tests/fixtures` |

### 1.1 版本口径裁定（计划 §6.5 要求的落盘处；本节是「P4 对外是什么版本」的唯一出处）

**裁定：本轮不 bump、不宣布。`[workspace.package] version` 保持 `0.5.0`，`Cargo.toml:13` 即证据。**

三个候选口径与取舍：

| 候选 | 内容 | 取舍 |
|---|---|---|
| A | `0.5.0 → 1.1.0`（按 `JPA-09-005` §4.5 标题「目标 1.1.0」照做） | **否**。1.1.0 的语义是「1.0.0 之上的增量」，而 **1.0.0 从未宣布**（P3 清单 §4.1 的 0.5.0 结论是 **PASS_WITH_LIMITATIONS**，§4 明写「七个分析/UI WP 未启动，因此 0.5.0 不是用户可见的分析产品」）。跳版会让对外接口沉默跨版，违反 `JPA-09-005` §3 原则 1「先闭环再扩展」与原则 6「每阶段可发布」 |
| B | 本轮顺手补宣布 M3 = 1.0.0，再 bump 1.1.0 | **否**。M3 的达成条件包含被 P3 判「属下一轮」的七个分析/UI WP，本轮一条都没做（O1 的冻结表）；用 P4 的完成反向推定 M3 已达成是入口文档裁定 §1 的**失效条件**明确禁止的 |
| C | **停在 `0.5.0`，把 P4 记为「0.5.0 之上的库能力增量，未对外发布」** | **采纳**。P4 的可交付性由**代码与证据**承担（CLI `jpa cpu analyze` / `jpa cpu quality` / `jpa report cpu` 真实可用，门禁轮 23 项 PASS），而不是由版本号为它背书 |

**由此推出的对外口径（必须在结论里说，不能只写在这里）**：本轮存在一处**内部不自洽**——`crates/app-cli` 已经新增了三条 CPU 命令（用户可见），而 `app-desktop` 的 CPU 页未翻转（用户不可见）。同一个 0.5.0 因此有两个面：CLI 面比已发布的 0.5.0 强，GUI 面与已发布的 0.5.0 一致。**处置**：不为此单独发版，改为在 §4.1 的限制第 4 条把这句话讲清楚，并把「CLI 出口是否算产品可见性」列为 M3 收口轮必须回答的问题（⇒ **D-70**）。

**解锁条件（唯一）**：M3 收口轮宣布 1.0.0 之后，P4 的能力才随 `1.0.0 → 1.1.0` 对外发布，且同轮执行 `nav.rs` 的 `View::Cpu` + `IMPLEMENTED` 3→4 + `app.rs` 分发臂（入口文档 §2 冻结表第三行）。「版本 bump」与「导航翻转」必须同轮发生，不得只做一个。

### 1.2 计数口径（计划 §Test Plan/§6.4 要求的固定四式，逐字沿用 P3 §1.2；本段是 §1 所有测试数字的算法）

四个数字一律由下面四条命令从同一份日志算出，**不允许改用 `test result` 行求和**（Doc-test 目标也输出 `test result:`，求和会把目标数与用例数混在一起）：

```bash
LOG=docs/reports/evidence/20261202T054051Z/04-test.log
grep -cE '^test [^ ].* ok$' "$LOG"          # passed   → 1 843
grep -cE '^test [^ ].* FAILED$' "$LOG"      # failed   → 0
grep -c '^test result: ok' "$LOG"           # 测试目标 → 95
awk '/^test result:/{s+=$8} END{print s+0}' "$LOG"   # ignored → 5
```

**`awk` 取 `$8` 而不是 `$4`**：`test result: ok. 4 passed; 0 failed; 2 ignored; ...` 里 `$4` 是 passed、`$8` 才是 ignored。写成 `$7` 会恒得 0（本轮踩过，故把这条写进清单而不是留在对话里）。

**主 workspace `ignored = 5` 的逐项构成**（不接受「5 个忽略」这种无法核对的写法）：

1. `the_peak_follows_key_cardinality_and_not_the_sample_count`（`crates/analysis-cpu/tests/resource_budget.rs`）——需独占机器 + **release 档**，由 `scripts/baseline.sh --only cpu` 以 `-- --ignored` 调用；
2. `a_key_budget_caps_the_peak_and_says_so`（同文件）——同上；
3. `cli_end_to_end_latency_matches_the_recorded_baseline`（`crates/app-cli/tests/perf_baseline.rs`）——P3 起即在，需独占机器且显式选 profile；
4. `kernel_type_operations_are_measured_and_written_to_csv`（`crates/kernel/tests/bench_types.rs`）——P3 起即在，微基准需独占 CPU；
5. `crates/kernel/src/procres.rs - procres::CountingGlobalAllocator (line 231)`——```` ```ignore ```` doctest，是文档示例而非可执行用例（P3 已登记）。

即：**P4 新增的 ignored 只有第 1、2 两项**，其余三项沿用 P3（这解释了 P3 的 `ignored=3` → P4 的 `5`）。

**poc workspace `ignored = 5` 是另一套构成**（同一份四式跑 `08-poc-test.log` 得 436 / 0 / 30 / 5）：`jfr::tests::probe_real_chains`（`poc-05-profile/src/jfr.rs`，需真实 GD-S02）、`render::tests::probe_million_nodes`（`poc-10-flame/src/render.rs`，需 release）、以及 `poc-10-flame/tests/resource.rs` 的三条 `aggregation_output_is_bounded_by_key_cardinality` / `frame_time_decouples_from_total_node_count` / `million_node_tree_fits_the_pixel_budget`。

**跨轮可复现性不以计数相同为准**，而以「用例名集合 diff」为准：`scripts/verify-increment.sh` 输出全名差异 / 叶子名差异 / 总数三段，判 `EQUIVALENT` 或 `DRIFT`，`DRIFT` 必须逐条归因。本轮的三次运行（权威轮 + 两次增量轮）：

| 标识 | 基线 | passed / 目标 / ignored / failed | 集合判定 | 归因 |
|---|---|---|---|---|
| 门禁轮 `20261202T054051Z` | （权威轮，不比差异） | **1 843 / 95 / 5 / 0** | — | — |
| `POST-DOCS-VERIFY-P4R1` | 上面那份 `04-test.log` | **1 847 / 96 / 5 / 0** | **DRIFT**（叶子名差异 4 行） | 四条全部来自新增文件 `crates/analysis-method/tests/real_format.rs`（`tests/real_format = 4 passed / 0 ignored` 实测在该日志里）——即 §5.2 记录的 WP-P4-010/011 真实格式补测，**不是回归**；`src_digest_start == src_digest_end == d81409ed2842dc58`（公式见下）⇒ **FRESH** |
| `POST-DOCS-VERIFY-P4R2`（终验轮，UTC **2026-12-02T07:58:12Z**） | `POST-DOCS-VERIFY-P4R1-test.log` | **1 847 / 96 / 5 / 0** | **EQUIVALENT**（全名差异 **0 行**、叶子名差异 **0 行**） | 用例集合与总数与 P4R1 完全相同 ⇒ 定稿**未增删改任何用例**。但本轮 `src_digest_start == src_digest_end == c0638b0d8ef7e4e0` **≠** 权威轮的 `d81409ed2842dc58`：唯一 `*/src/*` 差异文件是 `crates/analysis-method/src/identity.rs` 的**纯 `//!` 注释**改写（⇒ **D-78**，含可复算的 blob diff） |

**代码内容哈希（判定证据是否覆盖当前代码）**：

```bash
find crates poc -type f -name '*.rs' -path '*/src/*' -not -path '*/target/*' \
  | LC_ALL=C sort | xargs shasum -a 256 | shasum -a 256 | cut -c1-16   # → d81409ed2842dc58（权威轮 / P4R1）；交付态实测 c0638b0d8ef7e4e0，差因 ⇒ D-78
```

该公式就是 `scripts/quality-gate.sh` 的 `src_digest()` 本体；权威轮与 `P4R1` 两轮实测**同值**（`d81409ed2842dc58`），但**第三轮 `P4R2` 实测为 `c0638b0d8ef7e4e0`**——因此本轮**不能写**「文档定稿未动代码」，只能写「文档定稿只动了一处 `//!` 注释，行为由 P4R2 的 EQUIVALENT 与「非注释改动行 **0** 条」共同钉住」（⇒ **D-78**）。**已知缺口照 P3 PD-6 沿用，并补一个反向实例**：它只看 `*/src/*.rs`，`tests/` 与夹具的改动看不出来（P4R1 的 +4 用例正是靠用例名集合而非 digest 归因的）；反过来，`src/` 里不影响任何用例的注释改动**digest 抓得到而集合判定抓不到**（P4R2 即此）。结论：**两个判据必须一起看，任一单独使用都会漏**。

## 2. 工作包一览

> 「官方名称」列一律取 `JPA-09-002` §9 的 `JPA-WP-P4-0nn` 标题原文；「本轮实际展开范围」列才是本层验收口径，不拿来自改包名。逐包的八项证据在 `docs/reports/acceptance/WP-P4-001..012/README.md`（**12 份，严格 §16.2 八节**）。

### Stage 0（入口门禁补齐，串行前置，**已完成**）

| 项 | 内容 | 状态 |
|---|---|---|
| S0-1 | Profile Golden 数据集：`gen-synthetic-profile.py` + GD-P12/GD-P13 夹具 + `tests/golden/profile/*.yaml` 期望表 | **DONE**（`verify.sh` 176 / 350 两条读数，⇒ §1） |
| S0-2 | POC-05（`poc/poc-05-profile/`）三臂 × §8.3 十二解析面 + §8.4 五语义 + §8.5 六条通过条件 | **DONE**，判定 **CONDITIONAL**（⇒ D-55） |
| S0-3 | POC-10（`poc/poc-10-flame/`）九类数据 / 九项算法 / 五约束 + **渲染可行性专项** | **DONE**，判定 **CONDITIONAL**、渲染专项 **PASS 且无需降级**（⇒ D-56） |
| S0-4 | 门禁步骤 `21-poc-05` / `21b` / `22-poc-10` / `22b` 接入（防空跑：rc ∈ {0,2} **且** 判定表标题必须在日志出现） | **DONE**（四步在同轮全部实跑并 rc=2 计通过） |
| S0-5 | 入口判定 + 三条架构裁定书面化 | **DONE**（入口文档 §1 / §2 / §3） |

### Stage 1~6（WP-P4 十二包）

| WP | 官方名称（`JPA-09-002` §9） | 落点 crate | 本轮实际展开范围 | 状态 |
|---|---|---|---|---|
| 001 | Profile Adapter | `parser-profile` + `data-access` | **只交付文件形态适配**（来源→统一 Profile 模型）：`entity_store/profile.rs` 的 `ParsedRecord → domain::profile::*` 映射、`sample_from_parts` 与 JFR 路径收敛为单一构造门、collapsed 落库往返 + 真实夹具端到端 3 例（`entity_store.rs` 集成测试 14 → **17**）；**在线 `ProfilerAdapter`（start/stop/status）属 P7 `collector-profiler`** | **ACCEPTED**（带限制） |
| 002 | Profile Parser | `parser-profile` | collapsed 解析器（lib 63 用例）+ 六级识别 + 帧形态证据标注（Java / native / inline marker，**只标证据不猜语义**）+ `STACK_TRACE` 独立批量通道 + `BatchWriter` 流式交付 + 三档 `OutcomeCounts` 与 `confidence_limit` 降级；`stack` 多行变体与 `html` 变体**显式声明未支持**（⇒ D-71） | **ACCEPTED** |
| 003 | Profile 质量检测 | `analysis-cpu/src/quality.rs` | 四维探测器（丢样 / 时间异常 / 栈缺失 / 权重异常）+「数据不完整」以 `ProfileQualityDimension::Completeness` 承接官方第五项；**只记录观测值不打分**；`tests/quality_profile.rs` 20 例 | **ACCEPTED**（规模档缺实测 ⇒ D-66） |
| 004 | CPU Profile 聚合 | `analysis-cpu` | `context.rs` 加性 wrapper（**一切求和必须过 `may_sum_with`，无旁路**）+ `aggregate.rs` 按线程/方法/栈/时间窗四维分片，`absorb` + `merge` 幺半；`golden_aggregation.rs` 逐数字对账；`semantics.rs` **20 条负例**；`resource_budget.rs` 键基数与键预算两例 | **ACCEPTED** |
| 005 | Self / Total 指标计算 | `analysis-cpu` | sample-count 与 weight 两套 Self/Total + Self%/Total%；口径引用 `ProfileMetric::caveat()` 原文；归一化只认同路径 + 可采信身份；断言 `Total == Self + Σ子 Total`；零分母出 `n/a` 不出 `0.00%` | **ACCEPTED**（不做 count × 周期估算 ⇒ D-59） |
| 006 | CPU 热点分析 | `analysis-cpu` + `app-cli` | 热点线程 / 方法 / 类 / 调用栈四轴 Top-N（固定堆、`heap_matches_a_full_sort` 证截顶不是近似）+ 占比分母显式声明 + `jpa cpu analyze --top` 出口 | **ACCEPTED**（出口未并行 ⇒ D-57） |
| 007 | 火焰图数据模型 | `visualization` | `FlameGraphDataset` / `FlameNode` / `Layout` + 栈归并建树（递归保形不抹平）+ 宽度=聚合权重或声明估计值（count-only **拒给宽度**）+ 零权重节点保留计数占 0 宽 + 布局逐字节确定性 + JSON/SVG 纯字符串导出（CLI 无 GUI 也能出图） | **ACCEPTED**（导出不做像素聚合 ⇒ D-62） |
| 008 | 火焰图渲染 | `app-desktop/src/flame.rs` | egui `Painter` 矩形绘制 + 像素折叠 + 视口裁剪 + 后台建树 `Arc<FlameSnapshot>` + 离帧降级 + 离屏 6 例（1 001 / 10 000 节点真出图元，`CONSERVED: true` 接回 golden 口径）；**产品导航未翻转**（⇒ D-61） | **ACCEPTED**（不带用户可见 CPU 页） |
| 009 | 差分火焰图 | `visualization/src/diff.rs` + `domain` §12 | 节点匹配 / 五带分档 / 归一化 / 基线为零 / 差分置信度；**入口第一参数强制 `ComparabilityVerdict`**，非 COMPARABLE 一律不出数字；`tests/diff.rs` 17 例（含「verdict 自称 COMPARABLE 但被证据反驳仍拒」） | **ACCEPTED**（跨数据集只出结论 ⇒ D-63；无规模档 ⇒ D-68） |
| 010 | 方法身份解析 | `analysis-method/src/identity.rs` | `Frame`(+Java/Native 身份)+ClassLoader 上下文 → `domain::method::MethodIdentity`；**唯一裁决入口 `is_admissible()`**；不可判定出显式 `Unresolved` 计数，禁止用「类名+方法名」降级冒充；`declared_only` / `content_addressed` 两档证据 + 真实格式补测 `real_format.rs` 4 例（真 JFR 链 + 第三方 `jfr` 工具独立复核） | **ACCEPTED**（两条真实来源都产不出可采信身份 ⇒ D-65） |
| 011 | 方法调用分析 | `analysis-method/src/callgraph.rs` | 调用树/图/边类型 + caller/callee/path 查询 + `should_collapse_in_attribution()` 折叠 synthetic/bridge + 递归与数据环路可区分；**调用次数无计数证据即 `None`**（§18.3-4） | **ACCEPTED**（零消费者 ⇒ D-64） |
| 012 | 方法性能差分 | `analysis-method/src/diff.rs` | 版本 / 时间窗 / 基线三类差分，**第一步即消费 `ComparabilityVerdict`**，`NOT_COMPARABLE` 时只出结论不出数字；10 例集成里 7 例是负例 | **ACCEPTED**（CLI 侧同类限制 ⇒ D-63） |
| — | domain §12 差分契约（Stage 5.0） | `domain` | 追加 `ComparabilityVerdict` / `ComparisonDimension` / `ProfileBaseline` / `ProfileComparison` / `NormalizationStrategy`（纯数据 + 不变量，**不加启发式**）；同步 `enum_cardinality.rs` 与 `serde_contract.rs`；`profile.rs` 2 136 → **3 537 行** | **DONE**（放 domain 的理由与禁边分析见入口文档裁定 §3 末段） |
| — | CLI + 报告出口（Stage 6.1/6.2） | `app-cli` / `application` | `jpa cpu analyze \| quality`（`cpu_analyze.rs` **16 例**）+ `jpa report cpu`（JSON + Markdown，`report_cpu.rs` **6 例**）+ `application/src/report/` 最小报告（caveat 原文 / 来源追溯 / Partial 声明 / 质量摘要）；`tests/parity.rs` 4 例钉 CLI 与 Desktop 的 Profile 语义一致 | **DONE**（`report` crate 未拆 ⇒ D-60） |
| — | Fuzz 第 4 目标（Stage 6.3） | `fuzz` | `parse_profile.rs` 两臂 + 语料 76 条 + 门禁 `FUZZ_TARGETS` 三→四 + 基线报告 | **DONE**（⇒ §1 fuzz 行） |

**本轮明确不做**（照 P3 纪律：不留空、逐行交代交付到哪一步）：在线 Profiler 采集适配器（属 P7）、`report` 独立 crate（本轮置 `application/src/report/`，依 `JPA-09-005:285`，⇒ **D-60**；计划 §6.2 把这条归给「ADR-006 D6/D8」属引用错位，⇒ **D-54**）、CPU 页导航与产品可见性（受 O1/O2 冻结）、GC 分析与线程关系/死锁七个 P3 遗留 WP（仍属下一轮）、`analysis-core` 抽象层（受 O4/入口裁定 §3）。

## 3. PoC 结论（Stage 0 出口 → 本文件是 P4 侧 PoC 判定对产品的影响的唯一汇总处）

判定原文住在两份报告里，逐条对账住在入口文档 §1 的 E2/E3 行；本表只回答**「这个判定改变了产品的哪一处」**，不重述实验过程。

| PoC | 判定 | 关键读数（可复算） | 对产品的直接影响 |
|---|---|---|---|
| **POC-05 CPU Profile 解析** | **CONDITIONAL**（rc=2，门禁计通过；**不写成 PASS**，O5） | §8.5 六条通过条件 **5 PASS / 1 CONDITIONAL / 0 FAIL**；§8.3 十二解析面 **Observed 10 / Partial 2 / NotExpressible 4 处**（每处指名补位臂）；三臂中 **async-profiler 臂 NOT_RUN**（本机无二进制） | ① WP-P4-001 因此**只交付文件形态适配**，在线 `ProfilerAdapter` 标属 P7；② 样本语义 basis 只到 **`Inferred`** 不到 `Declared`（⇒ **D-55**）；③ `-d` 时间戳 / `-t` 线程前缀等 profiler 变体只在构造件上验过形状，故 `--weight-unit` / `--thread-prefix` 必须用户显式声明、缺省即降级而不猜（⇒ **D-56**） |
| **POC-10 聚合与火焰图** | **CONDITIONAL**，其中**渲染可行性专项 PASS 且无需降级** | §13.5 六条 **5 PASS / 1 CONDITIONAL / 0 FAIL**；§13.2 九类 **8 PASS / 1 CONDITIONAL**（丢样：collapsed 行格式无处承载 `lost_count`/`ratio`）；渲染四档 1k/10k/100k/1M 出图 **868 / 2 704 / 4 695 / 4 958** 个图元、最差帧 **0.22 ms** < 16.7 ms | ① **WP-P4-008 的实现形态就此定案**：像素折叠 + 视口裁剪 + 后台建树，不采用 POC-15 §14 的降级路径；② 入口 **D-P4-05 已闭合**：PoC 侧「10 万样本 RSS 980 MB / 聚合输出仅 2 001 键 / ≈1 146 B/节点」升格为 Stage 3 硬约束后，产品侧实测落在 `docs/reports/baseline/raw/20261202T003807Z/cpu-key-budget.log`——2 000 键 **1 360 272 B**、同键样本 **×100 → 逐字节相同 1 360 272 B**、20 000 键 **13 536 272 B**、键预算 1 000 时 20 000 格压到 **1 000** 格并输出 `PARTIAL` 完整性声明；③ 丢样的真实面仍空着，故 WP-P4-003 的丢样探测只在构造件上成立（⇒ **D-66**） |

**两处必须一起说、否则会被下游误读**：

1. **POC-10 补的是 POC-15 明确 NOT_RUN 的火焰图面，但补的层次相同于 ADR-006 的既有边界**：读数来自离屏 `Painter` 排版段，**不含 GPU 光栅化、输入分发与 winit 事件循环**（ADR-006 §7 N3 对表格页写的这条限制对火焰图同样成立）。因此「十万级帧时与总节点数解耦」是**排版段结论**，不是端到端结论，本轮不把它升级成后者（WP-P4-008 §6 同口径）。
2. **PoC 的规模曲线不可外推为本包吞吐**：POC-10 的 1k~1M 档量的是 PoC 自己的建树与绘制，不是 `analysis-cpu/src/metric.rs` 或 `hotspot.rs`。故 WP-P4-005 / 006 的性能节只声明结构性质与可证伪性（`heap_matches_a_full_sort`），**明确写出「1M 样本档本轮未取得」**（⇒ **D-66** / **D-68** 的同族处置）。把 PoC 数字搬到产品包上正是 P3 **D-49 / R-37** 警示过的假结论路径。

**入口门禁的最终状态**：`JPA-09-005:315` 的三条入口条件——E1（M3 达成）**不成立并按 D-P4-01 处置**、E2/E3（POC-05、POC-10 PASS）**按 CONDITIONAL 满足**、E4（深度分析门禁部分满足）**成立**。四步 `21-poc-05` / `21b` / `22-poc-10` / `22b` 在唯一门禁轮里**全部实跑且判定表标题在日志出现**（防空跑逻辑），rc 均为 2 计通过。

### 3.1 ADR 索引

**P4 未新增 ADR**，`docs/adr/` 仍是 **7 份**（ADR-000~006）。本轮的三条架构裁定刻意落在入口文档 §2 而不是升格成 ADR，理由是它们都可归到既有 ADR 的决策范围内，新建编号反而会让「P4 是否改变了执行/存储/渲染策略」被误读：

| ADR | 主题 | 状态 | 与 P4 的关系 |
|---|---|---|---|
| ADR-000 | MVP 口径裁定 | ACCEPTED | 未触及；本轮交付仍在 MVP 范围内的 CPU/方法分析 |
| ADR-001 | 执行模型（专用线程池） | ACCEPTED | **P4 是消费者**：并行只在 application 层用 `task::CpuPool` 分片 fold，四个新 crate 单线程确定（⇒ **D-57**）；未修订 `ConcurrencyLimits`（⇒ **D-58**） |
| ADR-002 | 统一事件模型 | ACCEPTED | 未触及；collapsed 走 `ParsedRecord` 既有 IR |
| ADR-003 | JVM 实例身份与能力模型 | ACCEPTED | 未触及；`CodeArtifact.digest` 的内容寻址用法沿用（WP-P4-010 的版本关联） |
| ADR-004 | 存储分层与选型 | ACCEPTED（编号更正见 P3 §3.1） | **有增列**：`profile_sample_index` / `stack_trace` 两表加 `recording_id` + `dataset_id` 列（6.1a），属既有分层内的加性变更 |
| ADR-005 | JFR 解析策略 | ACCEPTED（待用户复核） | **P4 的第二来源臂**：`jdk.ExecutionSample → profile::Sample` 是既有真相，collapsed 路径按 `sample_from_parts` 收敛到同一构造门（WP-P4-001）；`real_format.rs` 的独立复核沿用「JDK 工具不得当唯一 oracle，但可作交叉证据」 |
| ADR-006 | egui 渲染策略 | ACCEPTED（待用户复核；**P3 时火焰图不在决策范围**） | **本轮把火焰图放进了 D1~D8 的适用范围**：离屏可测视图层（D1）、窗口化数据源（D3）、帧内零分析（D6）、门槛数值（D8）。§7 的 N3（离屏帧时 ≠ 端到端帧时）**继续约束 P4 的渲染结论**；`report` crate 未拆的实际依据是 `JPA-09-005:285`「可先置于 application 内，成熟后拆分」，**不是本 ADR**（⇒ **D-54**）。另一处必须写清的冲突：本 ADR **:123** 自限「后续 P4/P5 的火焰图与对象图 WP **须另立 ADR，不得引用本文件**」，而 P4 实际在四份文件里引用了它 **10 处**（本清单 5 / 风险登记表 3 / 台账 1 / 追溯矩阵 1），`docs/adr/` 现只到 **006**（无 ADR-007）⇒ 属**越界引用**，性质与三层处置见 §5 的 **D-77** |

## 4. M4 出口判定

本节在 **Stage 6 出口**填完（计划 §6.4），判定框架与 P3 §4 同构：**每行的结论必须指向可复算命令或归档日志文件名**，不写描述性断言。DoD 四条原文取 `JPA-09-005:340`。

| 判定项 | 依据 | 结论 |
|---|---|---|
| 十二项 WP ACCEPTED（001~012） | `JPA-09-002` §16.2 八项证据 + `docs/reports/acceptance/WP-P4-001..012/README.md`（**12 份，实测各恰好 8 个 `## ` 节**：`for f in docs/reports/acceptance/WP-P4-*/README.md; do grep -c '^## ' $f; done`） | **ACCEPTED 12/12，但没有一项是无条件通过**——§2 表每行都带限制号。用例名与数字逐个进 `JPA-P0-003-追溯矩阵.md` **§3.5**（**16 个数据行** = 12 WP + domain §12 + CLI/报告 + Fuzz + 架构守护；表头另计）。可复算性：该节反引号里匹配 `^[a-z0-9_]+$` 且含下划线的候选 token **205** 个，其中 **175** 个逐个命中 `POST-DOCS-VERIFY-P4R1-names.txt`，余 **30** 个逐类交代（9 crate 名 / 10 测试目标名 / 5 表列字段名 / 3 函数名 / 1 fuzz 目标名 / 2 个 `#[ignore]` 真用例）；**模块级项数首轮有 5 处按印象写错已改**，复算算法已写进该节前言（⇒ **D-74**） |
| **DoD-1：真实 Profile 定位热点线程 / 栈 / 方法** | `grep -rln 'GD-S02' crates/` → **0 个文件**；`crates/app-cli/tests/cpu_analyze.rs:55,57` 的输入是 `profile/GD-P12-*/raw/cpu.collapsed` 与 `GD-P13-*/raw/wallclock.collapsed`，而 `GD-P12-*/meta.yaml:13-15` 明写 **`source: synthetic` / `source_program: scripts/gen-synthetic-profile.py` / `source_upstream: null`**；唯一真实臂 `crates/analysis-method/tests/real_format.rs`（**4 例**，输入真 JDK 21 `jdk.ExecutionSample` 栈链，期望 `total=10 371 / distinct=3` 由第三方 `jfr` 工具独立给出）的**结论就是身份裁决全部拒绝** | **未达成，按未达成写**（⇒ **D-55 / D-65**；风险 **R-41 / R-44**）：本轮达成的是「**在已知构造数据上**定位热点线程 / 方法 / 栈」——四轴 Top-N 与 golden 逐数字对账、CLI 与报告出口真实可用；「真实 Profile」一侧只有解析与映射面（`wp_p4_002_real_collapsed_fixture_normalizes_into_the_store_without_loss` 用的仍是合成 collapsed 夹具）与那条「必须全拒」的身份臂。**不写成达成的理由**：没有任何一条用例把真实 `.jfr` 喂进 `cpu_service` 再出热点数 |
| **DoD-2：差分比较通过可比性校验** | `domain/src/profile.rs:1865` 的 `ComparabilityVerdict` 是**唯一**可比性载体（全仓 `pub enum ComparabilityVerdict` 仅 1 处）；`visualization/src/diff.rs` 与 `analysis-method/src/diff.rs` 的入口第一参数强制它——`not_comparable_refuses_the_whole_tree_before_any_number`、`a_contradicted_verdict_is_refused_even_when_it_says_comparable`（verdict 自称可比但被证据反驳仍拒）、`cpu_and_wall_aggregations_cannot_be_merged`、`an_unstated_profile_type_never_proves_comparability` | **达成（库层不可绕过；产品层降级为只出结论）**：三处差分入口（火焰图 / 方法 / CLI）都在出数之前过判定，`NOT_COMPARABLE` 时不产数字。跨数据集 CLI 差分因缺两侧可比性证据而**只出结论不出数字**（⇒ **D-63**），这是判定生效而不是校验缺失 |
| **DoD-3：聚合指标与已知构造数据一致** | `crates/analysis-cpu/tests/golden_aggregation.rs` **9 例**逐数字对账 `tests/golden/profile/GD-P12.yaml`（53 行）/ `GD-P13.yaml`（38 行）；恒等式 `Total == Self + Σ子 Self` 由 `gd_p12_tree_identity_holds_on_every_node` 逐节点断言；确定性 `aggregation_is_deterministic_across_two_identical_passes` + 分片合并等价 `shard_merge_reproduces_the_single_pass_exactly`；夹具侧 `bash tests/fixtures/scripts/verify.sh` → **350 条断言 / rc 0**（⇒ §1 夹具自校验行） | **达成**：期望值唯一出处是 Stage 0 的 golden 表，分析层**不另写期望数字**（这是 §13.5 与计划 §Stage 3.5 的共同纪律）。两文件 20 例语义负例保证「一致」不是靠放宽判据换来的 |
| **DoD-4：大规模 Profile 聚合在 CPU Worker Pool 执行且满足资源预算** | `crates/application/src/cpu_service.rs:20-26` 原文「**本轮不并行**」并给出理由；`scripts/quality-gate.sh` 的 `13-baseline` 在权威轮 **SKIPPED**（需显式 `--baseline`），资源读数另出自 `docs/reports/baseline/raw/20261202T003807Z/cpu-key-budget.log`；`crates/analysis-cpu/tests/resource_budget.rs` 的**峰值两例是 `#[ignore]`**（⇒ §1.2 ignored 构成第 1、2 项） | **不达成（两个半句各缺一半）**：① 「在 CPU Worker Pool 执行」——幺半形状已备好（`absorb` + `merge`，1/2/4/8 分片不改结果已由 `shard_counts_one_two_four_eight_never_change_the_numbers` 钉住）但**出口未启用**（⇒ **D-57**），并行度修订也未提交（⇒ **D-58**）；② 「满足资源预算」——**键基数自变量满足**：2 000 键输出 1 360 272 B、同键样本 ×100 后**逐字节仍是 1 360 272 B**、20 000 键 13 536 272 B、键预算 1 000 时 20 000 格压到 1 000 并输出 `PARTIAL`；但**1M 样本档未取得**（⇒ **D-66 / D-68**），且峰值读数**不可逐用例归因**——`ru_maxrss` 是进程高水位，实测「预算 1 000」的峰值 39 509 673 B **高于**不设限的 30 613 666 B（⇒ 风险 **R-42**），故归因只用输出字节与格子数 |
| 不与 domain 重复建模（O7） | `grep -rnE 'pub enum (WeightSemantics\|WeightUnit\|ProfileType\|ProfileQualityDimension\|SamplingInterval)' crates/parser-profile crates/analysis-cpu crates/analysis-method crates/visualization` → **0 命中**；`pub enum WeightSemantics` 全仓只在 `crates/domain/src/profile.rs:383` 有产品侧定义（另一处在 `poc/poc-05-profile/src/model.rs:110`，属计划「PoC 自含实现、不 path 依赖产品 crate」纪律的范围，不构成第二真相）；口径文案是转引而非重写：`analysis-cpu/src/metric.rs:146` 与 `hotspot.rs:297` 的 `caveat()` 函数体分别是 `self.metric.caveat()` / `self.share.caveat()` | **达成**。唯一需要说明的相近名：`parser-profile/src/frames.rs:23` 的 `pub enum FrameKind` 是 **IR 侧帧形态证据**（Java/Inline/Native/Kernel/Unknown），domain 侧对应物是 `FrameType`，两者由 `data-access/src/entity_store/profile.rs:441-443` 做映射——**不在四个新 crate 里定义 domain 语义枚举**，`FrameKind` 经 `jpa_data_format` 门面进出 |
| 五条采样语义硬约束 | `analysis-cpu/tests/semantics.rs` **20 例负例** + `visualization` 侧 `incompatible_weight_basis_is_refused` / `the_second_gate_catches_a_different_weight_basis`；判据全部委托 domain：`analysis_layer_refusals_agree_with_domain_verdict` | **达成**：跨 unit / 跨 semantics / 跨 profile_type / 跨 recording 相加一律在 `merge` 处返回 `None`，无旁路（用签名堵不用文档堵） |
| 架构守护 | `cargo test --offline -p jpa-application --test architecture_guard`（权威轮 `04-test.log`）；`architecture_guard.rs:177` `let roster = 21usize` + 集合相等断言；`visualization` 已纳管进入口禁边；`data-format` 门面重导出第四解析器；`entity_store` 集成测试数 `assert_eq!(…, 17)`（= WP-P2 的 14 + P4 的 3）；`impl EntityMapping for` 实测 **18** 个（新增 `Stack`） | **达成**，且**计划预判的两处雷都按原文处置**（roster 17→21、14→17）。唯一与计划不符处：计划说 `:588` 是「锁死 entity_store 集成测试数」的 `assert_eq!(.., 14)`，实测该行区域是**两条不同的断言**——映射数用**下界** `assert!(mapped >= 17)`（故加 `Stack` 不需同步），集成用例数才是等式锁 ⇒ **D-75** |
| Fuzz 覆盖全部 Parser（`JPA-09-002` §7.2） | 四目标各实跑 132~133 s（exec 1 299 / 2 819 / 18 760 / 11 076）+ `parse_profile` 加长复跑 241 s / 23 848 runs / cov 1483；语料 54 → **76 条**；一次受控注入 panic 反证预言机有效 | **达成**（⇒ §1 fuzz 行与 `docs/reports/fuzz/P4-Fuzz-基线.md`）。**覆盖饱和是实测结论不是推测**：加长 111 s 覆盖数不再上升 |
| 版本口径 | `Cargo.toml:13` = `0.5.0`；`Cargo.lock` 里 **21 个 `jpa-*` 包全为 0.5.0**（非 0.5.0 者 0 个） | **按 §1.1 裁定 C 执行**：不 bump、不宣布，可交付性由代码与门禁轮承担；M3 收口轮才做「bump + 导航翻转」同一轮 |
| 体量 | `git diff --numstat -M f35bc41 -- crates fuzz` 非删除 `.rs` 新增 = **35 665**（`*/src/*` 25 546 + `*/tests/*` 10 088）；四个新 crate **+25 587**、六个被改稳定 crate **+10 137**；rename 命中 **0** | 计划未给 P4 行数预算（`JPA-09-005` §4.5 与计划 §Estimated Effort 只给「3 个迭代」），故**不设超限判定**，只把可复算体量落在这里备审 |
| 提交状态 | HEAD 仍是 P3 的 `f35bc41…`；`git status --porcelain` 实测 **242** 项（174 `A` / 1 `AM` / 66 `M` / 1 `MM`；`??` 为 0；早先记为 228，修正原因 ⇒ **PD-14**） | **未达计划要求**（⇒ **D-69**）：计划 §Stage 1 明写「唯一的稳定 crate 改动，**单独可回退 commit**」，P3 **PD-1** 也要求一个 Stage 一个 commit。本轮**全部未提交**，唯一原因是未获提交授权；已用 `git add` 暂存使「证据对应哪份代码」仍可由 `src_digest` + 用例名集合回答，但**可回退性不成立**——这是本轮流程层最实质的一条缺口 |
| 兼容性矩阵 | `rustup target list --installed` = aarch64-apple-darwin / wasm32-unknown-unknown / x86_64-apple-darwin / **x86_64-pc-windows-msvc**（**无任何 linux target**）；实跑 `cargo check --offline --workspace --target x86_64-apple-darwin` → **rc 0**；`--target x86_64-pc-windows-msvc` → **rc 101**，断在 `libsqlite3-sys` 的 `cc -c sqlite3/sqlite3.c` | **已声明并加严，且本轮补了 P3 缺的那一臂**：P3 D-44 只有 Linux 臂证据；本轮**新增 Windows 臂实测失败证据** `docs/reports/evidence/POST-DOCS-VERIFY-P4R2-CROSSCHECK-WIN.log`（同轮 x86_64-apple-darwin 通过件为 `…-CROSSCHECK-X86.log`）。结论：「target std 可得」**≠**「workspace 可交叉构建」⇒ **D-72** / **R-26 不宣布收窄** / **R-40** |

### 4.1 M4 结论

**PASS_WITH_LIMITATIONS（依 `JPA-09-005` §2.1 允限通过；不为凑 PASS 反复重测，PD-4）**：十二包 ACCEPTED、DoD-2 / DoD-3 有可复算证据、门禁轮 24 步中 23 项 PASS、1 项按设计 SKIPPED 且时效 FRESH、DoD-1 与 DoD-4 判**未达成**并已逐条量化。

四个必须随本轮一起说出来的限制（不是形式上的「已知限制」小节）：

1. **采集语义面只有合成证据**（**R-41** / **D-55 / D-56 / D-66 / D-73**）：本机无 async-profiler 二进制 ⇒ POC-05 三臂中真实 profiler 臂 **NOT_RUN**；`-d` 时间戳通道**只有形参没有实现**（`parser.rs:284` 恒传 `None`、`normalizer.rs:237` 写 `timestamp: None`）；丢样在 collapsed 行格式里无处承载 `lost_count` / `ratio`；样本权重语义 basis 只到 `Inferred`。因此「CPU Profiling 能力」的确切范围是**文件形态解析 + 聚合正确性**，不是**采集正确性**。
2. **方法级真实归因未验证过**（**R-44** / **D-64 / D-65**）：真实导出物只有 `类.方法` 文本，无 JVM 描述符 / 无 ClassLoader 标识 / 无类定义版本，所以身份裁决在真实链上**必须全拒**（`ledger.coverage() == 0.0`）。本轮把「全拒」当交付而不是缺口——但**不得被读成「真实数据已跑过归因」**；且 `jpa-analysis-method` 本轮**零产品消费者**，其真实效果只能由这 4 例承担。
3. **同一版本号两个面**（**R-43** / **D-61 / D-70 / O2**）：`app-cli` 已有三条用户可见 CPU 命令，`app-desktop` 的 `View` 仍是 12 项 / **3 项 IMPLEMENTED**、CPU 页未翻转。按已发布 0.5.0 复现会得到「CLI 有、GUI 无」。这是 O1/O2 冻结裁定的**直接后果**，故意不用版本号掩盖能力不对称；「CLI 出口是否算产品可见性」留给 M3 收口轮回答。
4. **并行与规模面只到结构性质**（**D-57 / D-58 / D-66 / D-68 / R-42**）：分析出口单线程（不启用 `CpuPool`），并行度修订未提交；1M 样本档未取得；`ru_maxrss` 进程高水位使峰值读数**不可逐用例归因**（已实测到会误导的方向相反读数）；离屏帧时 0.22 ms 是 **PoC 排版段结论**，不含 GPU 光栅化与事件循环（ADR-006 §7 N3），**不外推为产品吞吐**。

### 4.2 遗留项处置（入口清单 → 出口状态）

1. ~~Stage 0 入口门禁补齐：POC-05 / POC-10 缺失（`JPA-09-005` §4.5 硬前置）+ 门禁步骤 21/22。~~ **已完成**，判定 CONDITIONAL 且**未升格成 PASS**（O5）；四步 `21-poc-05` / `21b` / `22-poc-10` / `22b` 在权威轮全部实跑、判定表标题在日志出现（防空跑逻辑）。
2. ~~Stage 1 脚手架与守护接线（**单独可回退 commit**）。~~ 代码侧**已完成**（四处接线 + `builtin` 第四解析器 + 门面重导出，门禁点全绿）；**commit 未执行** ⇒ **D-69**，属流程层未闭合，不是技术未闭合。
3. ~~Stage 2~5 实装（EPIC-P4-01 / 02 / 03 / 04）。~~ **已完成**（§2 十二行 ACCEPTED）；`domain` §12 契约按裁定放 domain 而非任一 analysis crate（入口文档裁定 §3）。
4. ~~Stage 6 CLI / 报告 / Fuzz / 门禁轮 / 版本裁定。~~ **已完成**，其中 `report` 独立 crate 未拆（依 `JPA-09-005:285` 置 `application/src/report/`，⇒ **D-60**；计划 §6.2 归给 ADR-006 D6/D8 属引用错位 ⇒ **D-54**）。
5. **计划 §Stage 3 的并行度修订**（「默认取 `min(4, 逻辑核/2)`、绝不沿用 `task/src/concurrency.rs:119` 的 `max = available_parallelism()`」）→ **仍未提交**（⇒ **D-58**）。它不是 P4 库能力的阻塞项（四 crate 单线程确定），但是 DoD-4 的**直接前置**，列为 **P5 入口的环境/口径项**而不是继续挂在 P4 名下。
6. **采集侧三项遗留**：在线 `ProfilerAdapter`（start/stop/status）属 **P7 `collector-profiler`**（§4.5 明令 Profiler Adapter / Profile Parser / Profile Analyzer 三者不合并）；`-d` 时间戳通道实装属 P7（⇒ **D-73**）；真实 profiler 产物补采属 P7 环境项（⇒ **D-55**）。三项都在 §2 逐行交代了本轮交付到哪一步，**不留空**（O2 纪律）。
7. **M3 收口本身**（宣布 1.0.0 + 七个分析/UI WP + 导航翻转 + bump）→ **仍未闭合**，且它仍是本结论的前置：入口条件 E1 已按 **D-P4-01** 书面处置，M4 的对外可见性由 §1.1 裁定 C 冻结。**下一轮顺序必须是 M3 收口在前、P4 对外发布在后。**
8. **本轮新增遗留（证据协议）**：`real_format.rs` 把 PoC 取证件当期望值来源，而 `src_digest` 看不到 `tests/` 与 `poc/reports/**` ⇒ **R-45**。临时件 `.qoder-tmp/`（本轮取证落的 `cross-x86.log` / `p4-targets.txt` 两份）**不入库、在本节定稿后删除**（脱敏后的对应件是 `POST-DOCS-VERIFY-P4R2-CROSSCHECK-*.log`）。**兑现时的实测比这句更难看**：`cross-x86.log` 确实被 `.gitignore:18` 的 `*.log` 挡住，但 `p4-targets.txt` 因非 `.log` 后缀被先前的 blanket `git add -A` **捎带进了 index**（`git ls-files .qoder-tmp` 命中）——即「不入库」在写下时是假的。已 `git rm --cached` + 删除两份件 + `rmdir` 空目录，并把根因堵在仓库里：`.gitignore:72` 新增 `.qoder-tmp/`（⇒ **PD-14**）；长期做法（两个数字内联进测试、PoC 件降为交叉引用、重跑 PoC 前后 `git diff --stat poc/reports/data/`）写进风险行，**未固化进 `quality-gate.sh`**。

### 4.3 计划前提逐条对账（定稿后审计，⇒ PD-9）

计划的 §Summary / §Stage 各节把一批「现有资产」当作前提写给执行者。逐条回到原文实测，**不成立的写出来比声明都成立更有用**：

| 计划前提（原文位置） | 实测结果 | 结论 |
|---|---|---|
| `domain/src/profile.rs`（**2136 行**）已实现 P4 全部领域模型且带结构级守卫（§Summary） | 起点行数**准确**；本轮按 §Stage 5.0 追加后 `wc -l` = **3 537** | **成立**，且 O7「不重复建模」因此可直接兑现 |
| `parser-core/src/descriptor.rs:18,65` 已登记 `DataFormat::CpuProfile`（扩展名 **collapsed/stack/html**），「只差注册一个真解析器」（§Summary） | 登记确在；但「只差一个解析器」低估了冲突：本轮只实现 collapsed，`html` / `stack` 变体显式声明未支持（`unsupported_variants_are_declared_in_the_version_matrix`） | **部分成立** ⇒ **D-71**。计划 §Stage 2.1 自己已预告该冲突并要求登记偏差，本行即其落盘处 |
| `application/src/import_service.rs:889` 已把 `CpuProfile → DatasetType::Profile`（§Summary） | 该行号**逐字命中** | **成立**，导入链路无需改动 |
| `data-access/src/entity_store.rs:751,774,792` 已有 `EntityMapping` for ProfileSession/Profile/Sample（§Summary） | 三个 `impl` 均在，但**行号已整体后移**至 801/824/842（本轮新增 `Stack` @ 885 与文档注释扩写）；映射总数 **18** | **实质成立、锚点失效** ⇒ 并入 **D-75**（行号引用一律以符号名复核，不以行号为准） |
| `architecture_guard.rs:588` 的 `assert_eq!(.., 14)` 锁死 entity_store 集成测试数，加用例时必须同步（§Stage 2.2 门禁雷点） | 该处实为**两条断言**：映射数 `assert!(mapped >= 17)` 是**下界**（加 `Stack` 不需同步），集成用例数才是等式锁 `assert_eq!(…, 14 → **17**)` | **按计划执行了 14→17**；计划把两条断言合并描述，记 ⇒ **D-75** |
| `task/src/concurrency.rs:119` 的 `max = available_parallelism()` 不可沿用，须提修订建议（§Stage 3 并行度硬约束） | 本轮**未提交修订**，也**未在出口启用并行** | **未执行** ⇒ **D-57 / D-58**，转 P5 入口项（§4.2 第 5 条） |
| 磁盘预算先行，「本机可用实测 ~9 GiB」（§Stage 0.1，引 P3 D-49/R-37） | 定稿实测数据卷 **49 GiB 可用 / 77% 已用**（P3 记的 9 GiB 已回升）；本轮**未新增任何大文件**，大规模场景复用已入库 `GD-S02` | **前提本身按 P3 结论「会漂移」兑现**；本轮未撞限 ⇒ §1 磁盘行为唯一出处 |
| 入口门禁「§4.5 POC-05、POC-10 PASS」为硬前置（§Summary） | 两者只能判 **CONDITIONAL**（无 async-profiler 二进制） | **按裁定 §2 处置为 CONDITIONAL**，门禁 rc=2 计通过；**不写成 PASS**（O5） |
| 明确不做 / Rejected Alternatives 六条（不建 `analysis-core`、不引 rayon、火焰图模型不放 analysis-cpu、`ComparabilityVerdict` 不放 analysis-cpu 或 visualization、不顺手补 P3 的 UI/GC/死锁、不立即 bump 1.1.0） | 六条**全部未翻案**：workspace 21 crate 里没有 `analysis-core`；四个新 crate 依赖块只有 `jpa-kernel` / `jpa-domain` / `jpa-parser-core` / `serde` / `sha2`（**零 rayon**）；模型+布局+导出全在 `visualization`（`crate_is_egui_free` 机器可检）；verdict 在 `domain`；P3 七包仍标「属下一轮」；版本停 0.5.0 | **与计划一致** |

## 5. 偏差与差异登记（本轮新增）

> 编号接 P3 的 **D-53**（`docs/reports/JPA-P3-首轮交付物清单.md` §5 末行），本轮 **D-54~D-78** 共 **25 行**（`grep -c '^| \*\*D-' <本文件> §5 区间` 可复算）。与 P3 同规：§5 记**技术层**偏差，§7 记**流程层**偏差；每行都要能被复算命令或具体行号/日志名推翻，不写描述性断言。

| ID | 偏差 | 处置 |
|---|---|---|
| **D-54** | 计划 §6.2 把「`report` 独立 crate 拆分属后续轮」的依据写成「受 ADR-006 D6/D8」，但 `docs/adr/JPA-ADR-006-egui渲染策略.md:83,85` 的 D6 是「**帧内零分析成为可 CI 的长期门禁**」、D8 是「**门槛数值（回归基线）**」，两条都只管渲染，与报告代码归属无关；真正的授权在 `JPA-09-005:285`（最小报告能力可先置于 application，成熟后拆分） | 依据改指 `JPA-09-005:285`。§2「本轮明确不做」行、§3.1 ADR 索引行、§4.2 第 4 条三处已按此改写，不把计划的错误引用留在正文里 |
| **D-55** | 入口门禁 `JPA-09-005` §4.5 的前置写的是「POC-05、POC-10 **PASS**」，而本机**无 async-profiler 二进制**且 `--offline` 不可获取 ⇒ POC-05 三臂中真实 profiler 臂 **NOT_RUN** | 按入口文档裁定 §2 判 **CONDITIONAL** 并逐条登记限制（不是把 CONDITIONAL 说成 PASS，O5）；门禁步 `21-poc-05` / `21b` 以 rc=2 计通过（步骤既有语义）。产品侧后果写在三处：WP-P4-001 只交**文件形态**适配、§4 判定表 DoD-1 行判**未达成**、§4.1 限制第 1 条。真实产物补采属 **P7** 环境项（§4.2 第 6 条） |
| **D-56** | POC-10 同因只能判 CONDITIONAL；且 **collapsed 行格式不含权重单位与线程前缀声明**——`crates/parser-profile/src/normalizer.rs:11` 原文「字段，权重列也推不出单位。因此 profile-type 与 weight-unit 只能是……」 | 把「推不出」做成**显式声明项**而不是推断：`--weight-unit samples\|nanos\|millis\|micros\|bytes`（`crates/app-cli/src/main.rs:243,286-289`，含取值拒绝文案）与 `thread_prefix`（`normalizer.rs:172,263-264,476`），**未声明即降 `confidence_limit`** 并把 `thread_prefix_declared=false` 写进 provenance。时间单位缺省错报另由 `weight_semantics_for` 修正 + `ms`/`us` 声明 + 4 条单测兜住（6.1e）。**渲染专项相反，判 PASS 且无需降级**：四档 1k/10k/100k/1M 节点出图 **868 / 2 704 / 4 695 / 4 958**（×1 000 仅 ×5.7），最差帧 **0.22 ms < 16.7 ms** |
| **D-57** | 计划 §Stage 3.2 要求「分析 crate 单线程确定，**并行由 application 层把样本分片投 `task::CpuPool` 再 fold**」，而 `crates/application/src/cpu_service.rs:20-26` 原文是「**本轮不并行**」并写明两条实测理由（POC-08 §9.1：并行只在键基数足够大时有收益，`merge` 返回 `None` 时分片结果要回退重算；POC-15 A8：并行的第一笔代价是「两次运行结果不同」） | 不做「假装并行」也不做重写：保留 `absorb` + `merge` 幺半形状，先用 `shard_counts_one_two_four_eight_never_change_the_numbers` 把「分片不改结果」钉住，把开开关的**后置条件**留给 D-58。后果如实计入 DoD-4（§4 该行判不达成） |
| **D-58** | 计划 §Stage 3「并行度硬约束」要求向 `ConcurrencyLimits::default()` 提修订建议（取 `min(4, 逻辑核/2)`，绝不沿用 `task/src/concurrency.rs:119` 的 `max = available_parallelism()`）——**修订未提交**。锚点实测：`:104` 是 `let cpus = std::thread::available_parallelism()`，`:117-120` 是 `ClassLimit { class: SchedulerClass::Cpu, max: cpus }`，计划把两行合并写成了 `:119` 的一处赋值 | `task` 是稳定 crate，改默认并行度会影响 P2/P3 已验收的调度行为，**不在 P4 顺带改**（P3 O2 纪律）。列为 **P5 入口的环境/口径项**（§4.2 第 5 条）。行号形式差异与 **D-75** 同族，内容本身**属实** |
| **D-59** | WP-P4-005 不做官方文本里的「估计时间」＝ **Sample Count × 采样周期**换算 | 依 `JPA-02-003` §18.4「Sample Count ≠ 时间」：只有计数证据时**只出计数**并带 `ProfileMetric::SampleCount.caveat()` 原文；跨采样周期连原始 count 都不比（`different_sampling_periods_do_not_compare_raw_counts`）。写进 WP-P4-005 §7 第 1 条，**不留空**（O2） |
| **D-60** | `report` 独立 crate 未建，最小报告在 `crates/application/src/report/` | 依 `JPA-09-005:285`（计划 §6.2 自己已允许）。`JPA-09-002` §9 的 P4 十二包里**没有**报告包，故不构成包内缺项；拆分时机与「第二个报告消费者」一起属后续轮 |
| **D-61** | `app-desktop` 产品导航**未翻转**：`crates/app-desktop/src/nav.rs:59` 实测 `pub const IMPLEMENTED: [&'static str; 3] = ["Overview", "Tasks", "Settings"]`，`View` 仍 12 项、无 `View::Cpu` | 受 O1 冻结（M3 未宣布 1.0.0）。`flame.rs` 已 `pub mod`（`lib.rs:15`）并被离屏 6 例真实调用，但**普通用户从桌面进不去**。「bump + 翻转」必须同一轮（§1.1 唯一解锁条件） |
| **D-62** | **导出布局不做像素聚合**：`cpu_service.rs:27-30` 第二处口径写明两套布局——`viewport` 套描述「UI 会画什么」，`export` 套落进文件 | 裁定理由是「渲染降级不得丢分析数据」，正面证据是 `json_without_layout_still_lists_every_node` / `csv_keeps_every_node_even_when_the_layout_hid_it`。**代价**如实写：超大 Profile 的 JSON/SVG 尺寸随节点数线性增长（WP-P4-007 §7 第 1 条） |
| **D-63** | 跨数据集差分（CLI `--diff`）在缺两侧可比性证据时**只出结论不出数字** | 这是 DoD-2 的**生效形态**而非校验缺失：三个入口（`visualization/src/diff.rs`、`analysis-method/src/diff.rs`、CLI）共用同一个 `ComparabilityVerdict` 与同一判据，`NOT_COMPARABLE` 一律不产数字。WP-P4-009 / 012 §7 各写一行 |
| **D-64** | `jpa-analysis-method` 本轮**零产品消费者**：`grep -rln 'jpa_analysis_method\|jpa-analysis-method' crates/` 只命中本包（`Cargo.toml` + 5 个测试文件）、`crates/analysis-cpu/README.md` 的边界说明、`crates/application/tests/architecture_guard.rs` 的禁边名单——`crates/application` 与两个入口 crate 均未依赖它 | 后果是「身份账本 / 调用图」在 CLI 与桌面上**不可见**（WP-P4-010 §7 第 1 条、011 §7 同因），`jpa cpu analyze` 的方法热点走的是 analysis-cpu 的帧链路径。放开点在 M3 收口后的 CPU 页接线，届时 `MethodIdentity` 维度才进 CLI 输出 |
| **D-65** | 两条真实来源都产不出可采信 `MethodIdentity`：① collapsed 侧 `crates/data-access/src/entity_store/profile.rs:465-478` 明写「descriptor / ClassLoader / class version / Code Location 一律不填」⇒ `identity_is_admissible()` 为假；② 真 JFR 侧 `tests/real_format.rs` 的裁决结果就是**全拒**（`ledger.coverage() == 0.0`） | 把「全拒」当交付（负例即验收），**不用「类名+方法名」降级冒充**（`is_class_name_plus_method_name()` 专为此设）。同时给出可验证的闭合路径：`the_same_real_frames_resolve_once_evidence_is_declared_and_bound` 证「补齐声明与绑定后即可解析」。风险 **R-44**；§4.1 限制第 2 条明写「不得被读成真实数据已跑过归因」 |
| **D-66** | 质量探测器（WP-P4-003）**无独立规模实测档**：`tests/quality_profile.rs` 20 例合计 **0.00 s**，`tests/resource_budget.rs`（`#[ignore]`）测的是聚合与键预算，POC-10 §10.4 / §11 给的是聚合与节点内存读数（1 000 键 × 100 000 样本 → RSS 980 MB，≈1 146 B/节点），**都不是质量探测器的耗时** | 本包只站得住「单趟累加、与键基数无关」这条**结构性**论断，不声称绝对开销数字。风险 **R-05** 的 P4 半句因此只落在键基数这一个自变量上；1M 样本档未取得同因为 `13-baseline` 在权威轮 **SKIPPED**（需显式 `--baseline`） |
| **D-67** | **后台建树只被走过、未被单独断言**：6 条火焰图离屏用例都经 `offscreen.rs:301` 的 `settled(view)` 等后台线程把快照交回（`spawn` 调用在 `:332/:366/:403/:439/:458/:494`），但没有一条断言「建树期间交一帧不会阻塞 / 会回空快照」；`view_starts_empty_and_reports_no_error` 只断未 spawn 时 `!is_building()` | WP-P4-008 §4 第 4 条按此措辞（**不声称**「后台建树已有用例锁定」，只声称已进主流程）。ADR-006 D6 的「帧内零分析」计数探针在火焰图侧也未落地，同属该项，补齐属 M3 收口轮真实交互期 |
| **D-68** | 差分**无规模档**：`visualization/tests/diff.rs` 17 例 0.00 s，未做十万节点对跑 | 「复杂度随较小树节点数上界」只是遍历性质（匹配按路径键哈希对齐，非全表笛卡尔），**不是实测结论**；POC-10 §12 第 8 条已写明其差分只验判定与拒数（未跑规模档、未验着色分档）。风险 **R-05** 的差分臂 |
| **D-69** | **提交状态未达计划**：HEAD 仍是 P3 的 `f35bc413d8e766f53cdd67593843407c1dcd60e6`，`git status --porcelain` 实测 **242** 项（174 `A` / 1 `AM` / 66 `M` / 1 `MM`，`??` 为 0；该数首轮记为 228，修正 ⇒ **PD-14**），而计划 §Stage 1 明写「**单独可回退 commit**」、P3 **PD-1** 要求一个 Stage 一个 commit | 唯一原因是**未获提交授权**，不是技术未闭合。缓释：改动已全部 `git add` 暂存（**这句在写下时并不成立**——P4R2 的 8 份证据件当时仍是 `??`，补 `git add` 之后才成立 ⇒ **PD-14**）。「证据对应哪份代码」仍可由 `src_digest=d81409ed2842dc58` + 用例名集合回答；但**可回退性不成立**——这是本轮流程层最实质的一条缺口，故 §4 判定表把它单列一行而不是并入 §7 |
| **D-70** | 同一个 `0.5.0` 有**两个面**：CLI 三条 CPU 命令用户可见，桌面 CPU 页不可见 | 不为此单独发版（§1.1 末段）；把这句话写进 §4.1 限制第 3 条，并把「CLI 出口是否算产品可见性」列为 M3 收口轮必须回答的问题 |
| **D-71** | `crates/parser-core/src/descriptor.rs:65` 登记的 `CpuProfile` 扩展名是 **collapsed/stack/html**，本轮只实现 collapsed | 不改 descriptor（回写声明会掩盖能力面，违反 §4.3「能力属实」）；改为在 `ParserDescriptor` 侧把 `html` / `stack` **显式声明未支持**，由 `unsupported_variants_are_declared_in_the_version_matrix` 钉住，WP-P4-002 §3 能力矩阵逐格标注 |
| **D-72** | 兼容性矩阵只在**单机 macOS** 取得：`--target x86_64-apple-darwin` → **rc 0**；`--target x86_64-pc-windows-msvc` → **rc 101**（断在 `libsqlite3-sys` 的 `cc -c sqlite3/sqlite3.c`）；`rustup target list --installed` 里**无任何 linux target** | 结论限定为「本机可得证据」，不外推：target std 可得 **≠** workspace 可交叉构建。证据 `docs/reports/evidence/POST-DOCS-VERIFY-P4R2-CROSSCHECK-{X86,WIN}.log`（P3 D-44 只有 Linux 臂失败证据，本轮补的是**相反方向**的一臂）。**R-26 不宣布收窄**、**R-40** 保持 |
| **D-73** | async-profiler `-d`（相对时间戳前缀）通道**只有形参没有实现**：`crates/parser-profile/src/parser.rs:284` 恒传 `session.session_record(input_size, lines.len() as u64, None)`，`normalizer.rs:237` 写 `timestamp: None`，而 `normalizer.rs:250-283` 存在消费该字段的分支 | 登记为「**已声明未实装**」而不是「已支持」；`-t` 线程前缀则相反（有实现、构造件 hc-03 验过形状，但真实样本未验）。实装属 **P7** 采集侧（§4.2 第 6 条）。风险 **R-41** |
| **D-74** | **追溯矩阵 §3.5 首轮有 5 处模块级项数按印象写错**（WP-P4-008 `flame::tests` 8→**7**、009 `diff::tests` 9→**10**、010 `identity::tests` 14→**13**、011 `callgraph::tests` 7→**6**、012 `diff::tests` 6→**5**）。根因是两种错计数法：拿 `POST-DOCS-VERIFY-P4R1-names.txt` 做前缀 grep（该文件存的是**去前缀叶子名**，命中恒 0）；或在全日志范围按 `<module>::tests::` 前缀计数（`flame::tests` 在 app-desktop 与 visualization、`diff::tests` 在 visualization 与 analysis-method **互相串计**） | 五个数字全部改为从归档日志按 `Running unittests src/lib.rs (…deps/<crate>-<hash>)` 到其 `test result: ok. N passed` **分段内**计数，并与源码 `#[test]` 计数双向吻合；复算算法与六个 crate 的复算真值已写进该节前言（`jpa_parser_profile` 63 = tests 25 + detector 12 + normalizer 10 + frames 9 + grammar 7；`jpa_analysis_cpu` 61 = aggregate 18 + context 10 + hotspot 20 + metric 11 + tests 2；`jpa_analysis_method` 26 = identity 13 + callgraph 6 + diff 5 + tests 2；`jpa_visualization` 61 = flame 15 + layout 13 + diff 10 + export::json 7 + export::svg 7 + export 6 + tests 3；`jpa_app_desktop` 19 = flame 7 + app 5 + events 4 + nav 3；`jpa_data_access` 53 含 `entity_store::profile` 34）⇒ **PD-10** |
| **D-75** | 计划的**代码锚点与实测不符**两处：① §Summary 说 `entity_store.rs:751,774,792` 的三个 `EntityMapping`，实测已整体后移至 **801/824/842**（本轮新增 `Stack` @ **885**），映射总数 **18**；② §Stage 2.2 说 `architecture_guard.rs:588` 是「锁死 entity_store 集成测试数的 `assert_eq!(.., 14)`」，该处实为**两条不同断言**——映射数用**下界** `assert!(mapped >= 17)`，集成用例数才是等式锁 `assert_eq!(integration.matches("#[test]").count(), 17)` | 等式锁按计划同步 **14→17** 并更新 WP-P2 README 证据行；下界那条**不需要动**（这正是加 `Stack` 没踩雷的原因）。纪律：**行号锚点一律以符号名复核后再引用**，计划给的行号只当查找起点（§4.3 已把这行写进逐条对账表；D-58 的 `concurrency.rs:119` 属同一族） |
| **D-76** | 本清单 **§1 / §1.1 / §4.1 三处**把门禁轮步数写成「**21 步 = 20 PASS + 1 SKIPPED**」，实测该轮 `summary.txt` 有 **24 条步骤行 = 23 PASS + 1 SKIPPED**（`01..12` / `13-baseline`=SKIPPED / `14` / `15` / `16..20` / `21` / `21b` / `22` / `22b`） | 三处已改为 **24 / 23 / 1** 并附复算式（⇒ §1 首行）。**根因与 D-74 同族**：把计划 §6.4 里「门禁步骤 **21/22**」的编号误当成步数总量。⇒ **PD-10** |
| **D-77** | **ADR-006 自限适用范围与实际引用冲突**：`JPA-ADR-006-egui渲染策略.md:123` 原文「后续 **P4/P5** 的火焰图与对象图 WP **须另立 ADR，不得引用本文件**」，而 P4 在四份文件里引用它 **10 处**，且 `JPA-P1-工作包台账.csv:44` 的 WP-P4-008 依赖列直接写着 `ADR-006`，`docs/adr/` 现只到 **006**（无 ADR-007） | 三层处置：① **不回改 ADR-006 本体**——它是 ACCEPTED（待用户复核）的决策记录，P4 无权改它的适用范围；② **不补空壳 ADR-007**——本轮没有发生与 ADR-006 相反的新决策（像素折叠 / 视口裁剪 / 后台建树三条机制与门槛数值全部沿用 POC-15 的同一测量协议 + POC-10 火焰图专项读数），写一份「决定沿用」的 ADR 属文档通胀；③ **把引用性质写实**：10 处里 §3 与 §4.1 是**用 §7 N3 收紧结论**（离屏帧时 ≠ 端到端，方向保守），只有 §3.1 与台账依赖列是**当决策依据**用——正是这两处越界，已在 §3.1 行内标为越界引用，并把「补立 **ADR-007 火焰图与对象图渲染策略**（届时按 ADR-006 §后续项 3 把 D8 拆成排版段 / 端到端两套门槛）」列为 M3 收口轮文档项 |
| **D-78** | **定稿阶段动了一次 `*/src/*`，使权威轮证据不再逐字节覆盖交付态代码**：`crates/analysis-method/src/identity.rs` mtime = 本地 **14:26:28**（06:26:28Z），**晚于**权威轮的 `latest_code_mtime`（13:14:08）与 P4R1 归档时刻（14:17:43），于是 P4R2 的 `src_digest` 由 `d81409ed2842dc58` 变为 `c0638b0d8ef7e4e0`。改动内容**逐字可复算**：改前版本留在悬空 blob `a50b2c9c63a77fbd90be95b1b6985880b7fdb643`（41 867 B / **1 086** 行），改后是 index 里的 `a394315c5d4eb78dd82eafc8d489f3aa5b5df1a3`（42 261 B / **1 090** 行），`diff -u` = **1 个 hunk / 2 删 6 增 / +4 行**，且**非 `//!` 的改动行计数为 0**。修的是模块文档里「`IdentityVerdict::Resolved` 变体是私有的构造」这一**不实守卫表述**——实测 `:184` 是 `pub enum IdentityVerdict`、`:186` 变体公开（Rust 变体随枚举可见），真实约束点在**泄漏面**：`IdentityVerdict::admissible()` 与 `IdentityLedger::record()` 各再调一次 `is_admissible()`，负例 `record_refuses_to_bank_an_inadmissible_identity`（`:1065`）正是手搭假 `Resolved` 来验这两道闸 | 判定**行为零影响**，靠三条实测而不是「看起来像注释」：① 非注释改动行 **0** 条；② P4R2 用例名集合与 P4R1 **逐条相同**（全名 / 叶子名差异各 **0 行**，四式 **1 847 / 96 / 5 / 0** 不变）；③ 同轮 `fmt=PASS` / `clippy=PASS(rc=0)` / `test=PASS(rc=0)`。据此**不重跑门禁轮**（PD-4 禁止为凑绿重测），改为把权威轮适用范围**收紧一句**：`20261202T054051Z` 覆盖的是**至 13:14:08 的代码**，其后的 `src/` 差异仅本节这一处注释。复算命令 `git cat-file -p a50b2c9c… >/tmp/old.rs && git cat-file -p a394315c… >/tmp/new.rs && diff -u /tmp/old.rs /tmp/new.rs`（旧版能取回是因为它曾被 `git add` 过，属**悬空 blob**，`git fsck --dangling` 可抖出；**一旦 `git gc --prune` 就永久失去**，故这是本轮唯一一次、也是最后一轮该依赖它）。纪律回写 **PD-13** |

### 5.1 Stage 6.4 完成记录：唯一权威门禁轮、两次增量复验与证据归档

> 计划 §6.4 要求「`scripts/quality-gate.sh --offline --fuzz` 出**唯一权威**门禁轮 + 按 §1.2 固定四式统计用例数并归档」。**权威只有一份**：轮号 `20261202T054051Z`，其余一律标 `INCREMENT=1` 且不作 DoD 证据（`JPA-09-002` §16.3）。

1. **门禁轮**（`docs/reports/evidence/20261202T054051Z/`，**23 份步骤日志** + `index.md` + `summary.txt`，目录共 **25** 项；24 步里 `13-baseline` 按设计 SKIPPED 因此不落日志）：`--offline --fuzz`，**23 PASS + 1 SKIPPED**（`13-baseline` 需显式 `--baseline`），主 workspace **1 843 / 95 / 5 / 0**、poc **436 / 30 / 5 / 0**，`src_digest=d81409ed2842dc58`、`证据时效=FRESH`、`结论=PASS`。四个 P4 新增步 `21-poc-05` / `21b` / `22-poc-10` / `22b` 全部 **PASS(CONDITIONAL)** 且**判定表标题在日志出现**（P3 的防空跑逻辑：rc ∈ {0,2} 之外还要求日志里能 grep 到判定表标题，否则记 0 字节假绿 ⇒ P3 D-20 的教训）。
2. **P4R1 增量轮**（`POST-DOCS-VERIFY-P4R1*`，**7 份件**：`.txt` + `-test.log` + `-clippy.log` + `-names{,-base}.txt` + `-leaf{,-base}.txt`）：**1 847 / 96 / 5 / 0**，`fmt=PASS clippy=PASS(rc=0) test=PASS(rc=0)`，集合判定 **DRIFT**——叶子名差异 **4 行**且逐条命中 `crates/analysis-method/tests/real_format.rs`（见 §5.2），同轮 `src_digest_start == src_digest_end == d81409ed2842dc58` ⇒ **FRESH**。**不因为 DRIFT 就重跑撞绿**（PD-4）：差异有单一归因即可继续。
3. **P4R2 终验轮**（`POST-DOCS-VERIFY-P4R2*`，**9 份件** = 上面同构 7 份 + 2 份 CROSSCHECK；UTC **2026-12-02T07:58:12Z**，基线 = `POST-DOCS-VERIFY-P4R1-test.log`）：**1 847 / 96 / 5 / 0**，`fmt=PASS clippy=PASS(rc=0) test=PASS(rc=0)`，**全名差异 0 行 / 叶子名差异 0 行 ⇒ EQUIVALENT**，本轮自身 `src_digest_start == src_digest_end` 故汇总记 **FRESH**。**但两句必须分开读**：它证明的是「定稿**没有增删改任何用例**」，**不**证明「定稿没动 `src/`」——`c0638b0d8ef7e4e0` ≠ 权威轮 `d81409ed2842dc58`，差因是一处 `//!` 注释改写（⇒ **D-78**）。机制承 P3 **PD-6** 并给它补上**反向实例**：P4R1 是「集合变而 digest 不变」，P4R2 是「集合不变而 digest 变」。
4. **跨 target 核查**（`POST-DOCS-VERIFY-P4R2-CROSSCHECK-{X86,WIN}.log`，D-72 / R-26 / R-40 的唯一证据源）：两臂各 1 份原始 `cargo check` 输出，已按 `REDACT_RULES` 脱敏（`grep -c '/Users/'` 两份均 **0**）。**归档口径本轮补两条**：① 临时件写在 `.qoder-tmp/` 而不是直接写 evidence（避免未脱敏件混入），归档前统一脱敏；② 新建证据文件后立刻自跑一次 `grep -c` 自纠（⇒ **PD-12**）。
5. **fuzz 步骤**：`20-fuzz-smoke=PASS`（四目标，各 132~133 s）。基线读数、两轮加长复跑与「覆盖饱和是实测不是推测」的论据都在 `docs/reports/fuzz/P4-Fuzz-基线.md` 的 §4 DONE 行与 §6 复跑表（cov **1 478 → 1 483** 后不再上升）；**不存在** `P4-Fuzz-复跑证据.txt`（P3 才有），原因与口径写 §6 末条（⇒ **PD-12**）。

### 5.2 WP-P4-010 / 011 的真实格式补测记录（门禁轮之后追加，是 §1.2 DRIFT 的唯一归因）

权威门禁轮里 `analysis-method` 只有 **4 个测试目标**（lib 26 + `identity.rs` 8 + `callgraph.rs` + `diff.rs` 各若干），**不含真实格式**。补测是在定稿阶段做的，因此 §1.2 的 +4 必须在这里独立交代，否则「DRIFT 已归因」只是口头：

- **新增目标**：`crates/analysis-method/tests/real_format.rs` **4 passed / 0.00 s**，使本包由 57 用例 / 4 目标变为 **61 用例 / 5 目标**（WP-P4-010 README 首段已同步）；用例名四条为 `real_exported_frame_text_never_yields_an_admissible_identity`、`the_same_real_frames_resolve_once_evidence_is_declared_and_bound`、`real_chains_build_a_tree_whose_weight_matches_the_independent_jfr_total`、`a_real_chain_difference_reports_a_removal_without_inventing_numbers`（四条与 `POST-DOCS-VERIFY-P4R1` 的叶子名差异行**逐字相同**，可反查）。
- **输入不是被测代码的输出**：`poc/reports/data/POC-05-real-chains.txt`（`distinct=3` / `total=10 371`），源头是真实 JDK 21 产物 `tests/fixtures/jfr/GD-S02-jdk21-darwin-arm64-cpu/raw/recording.jfr`。
- **第三方独立复核**：`docs/reports/acceptance/WP-P4-010/evidence/jfr-tool-crosscheck.txt`（1 348 B，UTC 2026-12-02T06:16:46Z，`$JAVA_HOME/bin/jfr -version` = **21.0.13.1**）用 JDK 官方 `jfr summary` / `jfr print` 独立给出 `jdk.ExecutionSample` **10 371** 与栈链分布 **10 369 / 1 / 1**、`distinct=3`，与取证文件**完全一致** ⇒ 满足 `JPA-09-002` §16.3「期望值不得来自被测代码 / Mock 不得充当验收依据」。
- **结论方向是「拒」不是「通」**：真实导出帧文本只有 `类.方法`，无 descriptor / ClassLoader / class version，故身份裁决**必须全拒**（⇒ **D-65**）。这既是 DoD-1 判未达成的关键事实，也是本包最有价值的一条负例——它证明守卫在真实数据上生效，而不是只在构造件上生效。
- **遗留（⇒ R-45）**：本包把 PoC 取证件当期望值来源，而 `src_digest` 只看 `*/src/*.rs`、看不到 `tests/` 与 `poc/reports/**`。长期做法（两个数字内联进测试、PoC 件降为交叉引用、重跑 PoC 前后 `git diff --stat poc/reports/data/`）写在风险行，**未固化进 `quality-gate.sh`**。

### 5.3 定稿后审计的命中清单（⇒ PD-9，逐处可查）

定稿之后又做了一次**回到计划原文与归档日志**的逐条审计，抖出 5 类**不改变判定、但改变证据链完整性**的问题，全部已落盘：

| 类别 | 命中数 | 具体 | 落盘位置 |
|---|---|---|---|
| POC-10 章节误引 | **7 处** | 把渲染/内存读数引到 POC-10 不存在的 **§13.6 / §13.3**（那是计划里 `JPA-02-003` 的节号，不是本报告节号） | 改为 **§8.5 / §10.4 / §11 / §12**（本清单 §3、WP-P4-003/004/007/008/009 README、追溯矩阵） |
| 模块项数按印象写错 | **5 处** | `flame` / `diff` / `identity` / `callgraph` / `diff` 的 `::tests` 项数 | 追溯矩阵 §3.5（⇒ **D-74**，复算算法已写进该节前言） |
| 门禁轮步数写错 | **3 处** | 「21 步 = 20 PASS」实为 **24 步 = 23 PASS + 1 SKIPPED** | 本清单 §1 / §1.1 / §4.1（⇒ **D-76**） |
| 计划锚点失效 | **3 处** | `Cargo.toml:12`→**:13**（version）、`entity_store.rs:751/774/792`→**801/824/842**、`concurrency.rs:119`→**:104 + :117-120** | 本清单 §1 与 §4.3 对账表（⇒ **D-75** / **D-58**） |
| 夹具状态词与文件不符 | **1 处** | §1 夹具行写 GD-P12 / GD-P13 由 `PLANNED` 改 `VERIFIED / COLLECTED`，而 `tests/fixtures/INDEX.csv` 第 **4、5** 行的 `status` 列实测是 **`COLLECTED`**（同一文件另有 41 处 `VERIFIED`，两词不等价；§6 夹具条当初已写对，属**文件内自相矛盾**） | §1 夹具行改只写 `COLLECTED` 并标出误写来源（⇒ §1 夹具行现文） |

**审计不改变任何判定**：十二包仍 ACCEPTED、M4 仍 **PASS_WITH_LIMITATIONS**、DoD-1 / DoD-4 仍判未达成、四式仍 **1 843–95–5–0**（权威轮）与 **1 847–96–5–0**（两次增量轮）。**`src_digest` 一项本轮如实改口**：权威轮是 `d81409ed2842dc58`，交付态实测 `c0638b0d8ef7e4e0`，差因单列 **D-78**（不再是「零代码改动」而是「仅一处 `//!` 注释改动」）。补的是可复算性与口径准确性，不是结论。

## 6. 证据索引

**唯一权威门禁轮侧**（DoD 证据只在这一档；口径同 P3 §6，分两档是因为增量件不是证据）：

- 门禁轮归档：`docs/reports/evidence/20261202T054051Z/` 共 **25 项** = **23 份步骤日志**（`01-fmt.log` … `22b-poc-10-selftest.log`；**无 `13-baseline.log`**，该步在 `--offline --fuzz` 下按设计 SKIPPED 故不落日志）+ `index.md`（逐份状态与耗时）+ `summary.txt`（步数、时效三行、`结论=PASS` 的唯一出处）。测试数字唯一出处 = `04-test.log`（主 **1 843 / 95 / 5 / 0**）与 `08-poc-test.log`（poc **436 / 30 / 5 / 0**），四式命令在 §1.2
- P4 四个新增步的原始件：`21-poc-05.log`、`21b-poc-05-selftest.log`、`22-poc-10.log`、`22b-poc-10-selftest.log`（判定表标题均可 grep 到）；脱敏扫描 `15-redact-scan.log=PASS`；fuzz 冒烟 `20-fuzz-smoke.log`（四目标）
- 脚本本体（结论可复算的执行面）：`scripts/quality-gate.sh`（`21`/`21b`/`22`/`22b` 四步与 `FUZZ_TARGETS` 第四目标为 P4 新增）、`scripts/verify-increment.sh`（§1.2 的 `src_digest()` 与集合判定本体）、`scripts/baseline.sh`（`cpu` 步骤；13-baseline 未跑的原因见 §4 DoD-4 行）
- 资源/规模读数原始件（不属门禁轮，另档目录）：`docs/reports/baseline/raw/20261202T003807Z/cpu-key-budget.log`（键基数自变量与 `ru_maxrss` 反向读数）与同目录 `cpu-release-semantics.log`（release 档 `debug_assert` 空操作缺陷的修正证据）

**增量复验与文档侧**（均标 `INCREMENT=1`，**不作 DoD 证据**，`JPA-09-002` §16.3）：

- 增量链：`docs/reports/evidence/POST-DOCS-VERIFY-P4R1*`（**7 份**，DRIFT / 叶子名差异 4 行）→ `POST-DOCS-VERIFY-P4R2*`（**9 份** = 同构 7 份 + 2 份 CROSSCHECK；UTC 2026-12-02T07:58:12Z，EQUIVALENT / 差异 0 行 / `c0638b0d8ef7e4e0`）。两轮的 `src_digest` 差异单一归因在 **D-78**
- 跨 target 核查：`POST-DOCS-VERIFY-P4R2-CROSSCHECK-X86.log`（`--target x86_64-apple-darwin` → **rc 0**）与 `POST-DOCS-VERIFY-P4R2-CROSSCHECK-WIN.log`（`--target x86_64-pc-windows-msvc` → **rc 101**，断在 `libsqlite3-sys` 的 `cc -c sqlite3/sqlite3.c`）——**D-72 / R-26 / R-40 的唯一证据源**，两份均已脱敏（`grep -c '/Users/'` 各 **0**）
- 验收件：`docs/reports/acceptance/WP-P4-001..012/README.md` 共 **12 份**，严格 `JPA-09-002` §16.2 八节（复算式在 §4 表首行）；全仓唯一一份非 README 的验收件是 `docs/reports/acceptance/WP-P4-010/evidence/jfr-tool-crosscheck.txt`（1 348 B，JDK 官方 `jfr` 工具 **21.0.13.1** 给出的独立 `10 371 / 10 369·1·1 / distinct=3`，§5.2 第 3 条）
- PoC 报告与原始数据：`poc/reports/POC-05-实验报告.md`（三臂，真实 profiler 臂 **NOT_RUN**）与 `poc/reports/POC-10-实验报告.md`（**16 段**；渲染可行性结论在 **§8.5 / §10.4 / §11 / §12**——**引用时勿写成计划的 §13.x**，⇒ §5.3 第一类）；原始件 `poc/reports/data/POC-05-*`（含 `POC-05-real-chains.txt`）与 `POC-10-*`（run / selftest / perf-ignored 三组）；被测代码 `poc/poc-05-profile/`、`poc/poc-10-flame/`（自含实现，不 path 依赖产品 crate）
- 夹具与 golden（期望值唯一出处）：`tests/fixtures/profile/GD-P12-jdk21-macos-aarch64-cpu/raw/cpu.collapsed`（860 B）与 `GD-P13-jdk21-macos-aarch64-wall/raw/wallclock.collapsed`（152 B），两者 `meta.yaml` 明写 `source: synthetic`；`tests/fixtures/INDEX.csv` 第 **4、5** 行的 GD-P12 / GD-P13 状态已由 `PLANNED` 改 **`COLLECTED`**（含 size / sha256 / `expected_summary` 三列）；`tests/golden/profile/GD-P12.yaml`（53 行）/ `GD-P13.yaml`（38 行）；自校验 `bash tests/fixtures/scripts/verify.sh` → **350 断言 / rc 0**；生成器 `tests/fixtures/scripts/gen-synthetic-profile.py`
- 真实数据臂（复用已入库件，本轮未新采）：`tests/fixtures/jfr/GD-S02-jdk21-darwin-arm64-cpu/raw/recording.jfr`（≥**10 371** 条 `jdk.ExecutionSample`），同时是 POC-05 第二臂与 `crates/analysis-method/tests/real_format.rs` 的输入
- fuzz：`docs/reports/fuzz/P4-Fuzz-基线.md`（§4 四目标 DONE / cov 行，§6 两轮加长复跑表 cov **1 478 → 1 483** 饱和）；入库语料 **76 条 / 1 788 492 B**（profile **22** 条，目录内共 **77** 个文件 = 76 种子 + 逐条溯源表 `fuzz/corpus/README.txt`）；生成器 `fuzz/seed-corpus.sh`，目标本体 `fuzz/fuzz_targets/parse_profile.rs`。**与 P3 的一处差异如实写**：P3 有入库件 `P3-Fuzz-复跑证据.txt`，而 P4 的原始会话件目录 `fuzz/sessions/`（含 `20261202-131458`、`-132547-deep`、`-133119-deep2`）被 **`.gitignore:50`** 排除，故 P4 **没有**同名件，可审面是基线文档里逐字转录的 `Done` / `cov` 行（⇒ **PD-12**）
- 周边件同步：`docs/reports/JPA-P1-工作包台账.csv` **36 → 48 行**（12 个 P4 WP 各一行，`wc -l` 可复算）；`docs/reports/JPA-P0-003-追溯矩阵.md` **§3.5** = **16 个数据行**（12 WP + domain §12 + CLI/报告 + Fuzz + 架构守护；表头与分隔行另计，按 `### 3.5` 段落切分可复算）；`docs/reports/JPA-P0-技术风险登记表.md` 新增 **R-41~R-45**（编号接 P3 的 R-40）；入口判定与裁定 `docs/reports/JPA-P4-入口门禁判定与合规偏差.md`
- 临时件处置（兑现 §4.2 第 8 条，**本节落盘后已实际执行**）：`.qoder-tmp/cross-x86.log`（8 361 B，含**未脱敏**用户目录）与 `.qoder-tmp/p4-targets.txt`（121 179 B）已删除、空目录已 `rmdir`（`ls -d .qoder-tmp` → **No such file**），入库对应件即上面两份 `CROSSCHECK` 日志。**同一次核对抖出的两件事**：① `p4-targets.txt` 此前不是「未入库」而是**已在 index**（被 blanket `git add -A` 捎带），已 `git rm --cached` 后删除；② 上面说的 P4R2 **9 份件**当时实际只有 `-CROSSCHECK-X86.log` 一份是 `A`，其余 **8 份仍是 `??`**（本轮补了 `git add`）——复算式 `git ls-files docs/reports/evidence | grep -c P4R2` → **9**（⇒ **PD-14**）

## 7. 定稿纪律偏差（相对 P3 清单 §7 的冻结规则）

本节只记**流程层**偏差（§5 记技术层），编号接 P3 的 **PD-8**，本轮 **PD-9~PD-14** 共 **6 行**（`grep -c '^| \*\*PD-' <本文件> §7 区间` 可复算）。每条同样给「为什么要改」与「改后靠什么机制仍然可审」：

| ID | 偏差 | 理由与约束 |
|---|---|---|
| **PD-9** | **定稿不等于完成**：清单与 12 份 WP README 落盘后，又做了一次回到计划原文与归档日志的逐条审计，命中 **5 类 19 处**（POC-10 章节误引 **7** / 模块项数 **5** / 门禁轮步数 **3** / 计划锚点 **3** / 夹具状态词 **1**），全部落盘且**不改变任何判定** | 为什么要改：P3 PD-7 的三轮审计每一轮都还在抖出新问题，说明「写完」不等于「写对」，而 P4 的计划原文本身含三处失效锚点（D-58 / D-75）——不审计就会把它们当事实抄下去。改后靠什么仍可审：§5.3 表给出「类别 / 命中数 / 具体 / 落盘位置」四列，每处可 `grep -n` 回到原文；§4.3 另把计划的 9 条前提逐条对账。审计后**不回填本文件自身哈希**（PD-2 的自指限制无限次成立），改用 `git log --oneline` 自查 |
| **PD-10** | **项数与步数一律从归档件复算，禁止按印象或由编号推总量**：本轮两次命中——**D-74**（追溯矩阵 §3.5 首轮 5 处模块级项数错）与 **D-76**（门禁轮写成「21 步 = 20 PASS」，实为 **24 步 = 23 PASS + 1 SKIPPED**，目录实有 **23 份日志**） | 根因相同：把计划 §6.4 里「门禁步骤 **21/22**」的**编号**当成**总量**；以及两种错计数法（拿去前缀的 `names.txt` 做前缀 grep 恒 0；在全日志范围按 `::tests` 前缀计数致同名模块串计）。改后仍可审：§1 首行附 `grep -cE '^[0-9]{2}[a-z]?-[a-z0-9-]+=(PASS\|SKIPPED)' summary.txt`，§5.1 第 1 条解释了「24 步 / 23 份日志」的差额，追溯矩阵 §3.5 前言给了分段计数算法与六个 crate 的复算真值——三处都不依赖本文件的其他数字 |
| **PD-11** | **终端显示在 CJK 换行处插 phantom 空格，本轮再次命中并再次规避**：写 §5 前用 `repr()` 打印 line 255 / 257 / 280，终端显示为「判据 是」「覆盖饱和 是」「两 次增量轮」，而 python 探针实测**无空格版各命中 1 次、带空格版 0 次** | 纪律：编辑工具的匹配串**只能来自文件读取工具**，且每次编辑前先在 `python3` 里断言 `str.count(anchor)==1`（本轮 §1.2 / §5 / §6 / §7 的 10 个锚点全部先跑过这一步，含 3 个 130–180 字符的整行锚点）。P3 PD-8 已记过一次，本轮说明它不是偶发，且**同样适用于 `new_text`**：本轮一次替换就把 `P4-Fuzz-基线.md` 误打成 `P4-Fuzz-基line.md`（已改），因此**每次替换后必须读 diff**，不能只看工具返回的 success |
| **PD-12** | **新建或引用证据文件要过双重自检：先验存在性，再验脱敏性** | 本轮各命中一次：① **存在性**——§5.1 第 5 条初稿写「同轮复跑件 `docs/reports/fuzz/P4-Fuzz-复跑证据.txt`」，`ls docs/reports/fuzz/` 实测只有 `P3-…`，且 P4 原始会话件目录被 `.gitignore:50` 排除，属**照抄 P3 结构时的悬空引用**，已改为指向基线文档的转录行并在 §6 说明原因；② **脱敏性**——本轮新建的 `POST-DOCS-VERIFY-P4R2-CROSSCHECK-{X86,WIN}.log` 落盘后立刻 `grep -c '/Users/'`（均 **0**），而临时件 `.qoder-tmp/cross-x86.log` 实测含未脱敏用户目录，因此它只能当工作件、定稿即删。可审机制：§6 每条证据都带 `ls`/`wc` 可复算的件数或体积（7 份 / 9 份 / 25 项 / 76+1 条 / 1 348 B），不是「见某文件」一句带过 |
| **PD-13** | **定稿期若必须动 `crates/*/src/*.rs`（哪怕只改注释），要么赶在门禁轮之前，要么补跑 `verify-increment.sh` 并改 §1.2 的 `src_digest` 口径**——不允许只在正文别处写一句就略过 | 本轮实例即 **D-78**：一处 `//!` 注释改写在 P4R1 之后落盘，使权威轮哈希与交付态代码不一致。为什么值得单列：PD-3 把「内容哈希优先于 mtime」定成判据，而该哈希的语义是「证据覆盖哪份代码」——**注释也是代码内容**；若给「只是注释」开豁免，判据就退化成主观判断。可审机制：§1.2 现在同时给出两个哈希值 + 一条可复算 blob diff，且明写「集合判据与 digest 判据任一单独使用都会漏」；旧版内容留在悬空 blob 里可取回，但**`git gc --prune` 后不可取回**，所以正确做法不是指望恢复，而是**别在权威轮之后动 `src/`** |
| **PD-14** | **「已暂存」与「不入库」两句都必须用 `git ls-files` / `git status --porcelain` 复算，不能靠「我 add 过」的印象**：本轮两个方向同时失实——① **该入库的没入库**：§6 写下「P4R2 **9 份件**」时，其中 **8** 份仍是 `??`（只有先落盘的 `-CROSSCHECK-X86.log` 是 `A`）；② **不该入库的入了库**：`.qoder-tmp/p4-targets.txt`（121 179 B）被先前的 blanket `git add -A` 捎带进 index，而 `.gitignore:18` 的 `*.log` 只挡住同目录的 `cross-x86.log` | 为什么要改：D-69 的缓释整句依赖「改动已全部暂存」——证据件不在 index 里就得再加一句「可归档性也不成立」；而 §4.2 第 8 条承诺删除一个仍被跟踪的文件等于空话，同时 §1 的项数与 `??` 两栏都是错的（228 → **242**，174 `A` / 1 `AM` / 66 `M` / 1 `MM`；中途一度为 241，+1 来自收尾时 `.gitignore` 新增那条规则）。已执行：`git rm --cached` + 删两份临时件 + `rmdir` + 补 `git add` 八份证据件，并把根因堵在仓库里——`.gitignore:72` 新增 `.qoder-tmp/`（`git check-ignore -v .qoder-tmp/foo.txt` 已命中该行）。**不影响 `src_digest`**：该公式只哈希 `crates` 与 `poc` 两树下的 `*/src/*.rs`，本轮动的是 `.gitignore` 与 `docs/`，重算实测仍为 `c0638b0d8ef7e4e0`（= P4R2 轮值 ⇒ **D-78** 未因此失效） |
