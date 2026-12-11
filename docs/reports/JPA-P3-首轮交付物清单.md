# JPA-P3 首轮交付物清单（0.5.0 / 离线分析 MVP）

依据 `JPA-09-005` §4.4（P3 目标 / 入口条件 / 交付物 / 出口条件）与 §6（里程碑判定标准）；工作包定义 `JPA-09-002` §8（WP-P3-001~015）；证据闸门 `JPA-09-002` §16.2/§16.3；判定用语取自 `JPA-09-001` §16.5。本文件同时是 P3 计划 §0「已裁定口径」的落盘处。

## 0. 已裁定口径

| # | 口径 | 内容 |
|---|---|---|
| O1 | **本轮边界** | Stage A（P2 收口 + 入口门禁 PoC）+ Stage B（离线数据侧），交付 **0.5.0**：`[workspace.package] version` 由 `0.3.0` 升 `0.5.0`，对齐 `JPA-09-005` §4.4 标题 |
| O2 | **不判 M3** | WP-P3-008/010/011/012/013/014/015 七项本轮不启动，在 §2 一览逐行标注「属下一轮」，不留空 |
| O3 | **crate 粒度** | 按 `JPA-09-003` §4.5 拆出 `parser-core` / `parser-jfr` / `parser-gc-log` / `parser-thread-dump` 四 crate（引用更正：拆分规划在 `JPA-09-003` §4.5/§6.1，`JPA-07-005` §4.5 是 Analysis Layer，不是 crate 划分），`data-format` 回归 §4.3.3 的列式与序列化职责；**关闭 P2 登记的 D-4「 拆分留待 P3」**；`parser-registry` 并入 `parser-core`（沿用 P2 理由：内置清单单 点维护）⇒ 实际落地时内置清单不得不离开 `parser-core`，见 **D-27** |
| O4 | **Linux 验证** | 本机无 Linux 实机、无可用 Docker daemon。**Stage B 更正（⇒ D-44）**：原写的「`cargo check` / `clippy --target x86_64-unknown-linux-gnu` 与 `-linux-musl`」在本机**根本跑不了**（无 linux target std，离线不可 `rustup target add`，实测 E0463）⇒ 实际执行的只有同 arch 系的 `x86_64-apple-darwin` / `x86_64-pc-windows-msvc` 跨 target `cargo check`。运行时结论一律记**环境受限未完成**，**不宣布 R-26 收窄**，另立 **R-40**（跨 target 能编译 ≠ 目标平台运行时正确）；P2 清单 §8 第 4 项的关闭口径按此更正 |
| O5 | **提交授权** | Stage A、Stage B 各在「唯一门禁轮已归档 + 文档已定稿」之后落一个 commit（提交前告知文件范围）。这是本轮与 P2 的唯一流程差异，用于根治 R-30 |
| O6 | **文档纪律** | 继承 P2 清单 §9.2 冻结规则：易变数唯一权威在本文件 §1，其余位置只引用「§1 + 轮号 + 日志文件名」；纯文档编辑不使已发布数字作废；判定证据是否覆盖当前代码以**内容哈希优先于 mtime** |
| O7 | **规范边界** | 不修改任何规范正文；`JPA-09-001` §18 十四条技术决策约束为硬边界（尤其「不支持事件不得静默丢弃」「单次 Thread Dump 只出死锁候选」「RUNNABLE ≠ 正在用 CPU」） |
| O8 | **性能门槛的环境前置**（本轮新增，见 D-20 / D-23 / D-26） | 判延迟/吞吐门槛的门禁步骤（`12-poc-07`、`17-poc-08`）在起测前必须过**环境口径门**：主门 `busy% = 100 − %idle ≤ 25`，兜底 `load(1m) ≤ ncpu/2`（`--busy-limit` / `--load-limit` / `--load-wait` 可调；为何不再以 load average 作主门见 D-26）；12 的**主基准与每一次单臂隔离复测**各自都要过门；等待后仍超标则记 **DEFERRED**，**既不判 PASS 也不判 FAIL**，门槛证据沿用最近一次满足协议的实测轮 |

## 1. 交付基线（易变数唯一权威）

| 项 | 值 | 证据 |
|---|---|---|
| 版本锚点 | Stage A 交付态仍为 `0.3.0`（0.5.0 的 bump 属 Stage B 出口） | `Cargo.toml` `[workspace.package] version` |
| Git | 门禁轮与文档定稿时的 HEAD = `c6b74785`（main），当时工作树 **250** 个未提交变更（构成：`docs/reports` 87 / `poc/reports` 71 / `poc/poc-11-analysis` 58 / `poc/poc-03-jfr` 20 / `poc/poc-08-scale` 14 / `poc/poc-15-egui` 11 / `tests/fixtures` 5 / `poc/poc-07-storage` 4 / `docs/adr` 3 / `crates/task` 2 / 其余 4 个单文件）。**commit #1 = `25ce913`**，提交后工作树干净（R-30 在本轮不再反复）；本行是该数的唯一出处，文档编辑不使其作废（⇒ §7 PD-2）。自指限制：记录 `25ce913` 的这次编辑只能随 commit #2 入库 | 归档轮 `summary.txt` 的「工作树状态」行 + `git log` |
| 工具链 | rustc 1.99.1 / cargo 1.99.1 / clippy 0.1.99，全程 `--offline` | 同上 |
| 门禁轮（Stage A，**唯一一次含 PoC 实跑的权威轮**） | `docs/reports/evidence/20261201T010852Z/`：19 步中 **16 PASS + 1 SKIPPED(`13-baseline` 需显式 `--baseline`)** + 时效三行 `latest_code_mtime=1796087014` / `archive_started=1796087333` / `src_digest=cedcfd2b9f69969f` → **`证据时效=FRESH`、`结论=PASS`**（`16~19` 四步已接入，`12` 已编码 §9.2 门槛） | `summary.txt` + `index.md` |
| 关键门槛读数 | `16-poc-03=PASS(CONDITIONAL)`（连续三轮可复现 ⇒ D-20 修复坐实）；`12-poc-07=PASS`（新 busy% 主门生效，见 D-26）；`17-poc-08=PASS`（与 `12` 同轮跑而不互相污染）；`18-poc-11` / `19-poc-15=PASS`；`15-redact-scan=PASS` | 同步 `summary.txt` 与 `12-poc-07.log` 的 `[env]` 行 |
| 已中止轮（不作为交付证据） | `ABORTED-20261130T230505Z`（`04-test` 竞态失败）、`ABORTED-20261130T230756Z`（`redact_file` 原地截断致 `16-poc-03` 假失败 + `12-poc-07` 在 load 13 下判红）、`ABORTED-20261130T231703Z`（16~19 全绿、证据时效 FRESH，仅 `12-poc-07` 在 load 3.44~3.54 下按过松的上限判红，⇒ D-23）、`ABORTED-20261201T004220Z`（`16-poc-03` 修复后首次连续 PASS、DEFERRED 语义首次生效，但 `04-test` 因 D-24 竞态红且 `12-poc-07` 因 D-26 的不可能口径耗尽 15 分钟等待 ⇒ 人工终止于 17 前） | 四轮 `summary.txt` + 最后一轮的 `ABORT-REASON.txt` |
| 测试总量 | 主 workspace **1 144 passed / 55 个测试目标 / 3 ignored**；poc workspace **336 passed / 21 个测试目标**——均为轮 `20261201T010852Z` 的 `04-test.log` 与 `08-poc-test.log` 按计划 §11 固定四式所得 | `04-test.log` / `08-poc-test.log` |
| PoC 新增包 | `poc-03-jfr`、`poc-08-scale`、`poc-11-analysis`、`poc-15-egui`（`poc/Cargo.toml` members 共 8 个） | `poc/Cargo.toml` |
| 文档定稿后的复验（Stage A） | 只写文档后的 `fmt` / `clippy -D warnings` / 两侧 `test` 重跑结果与头部 `src_digest` 见 `docs/reports/evidence/POST-DOCS-VERIFY-P3A*.log` 与 `POST-DOCS-VERIFY-P3A.txt` | 同左 |

### 1.1 Stage B 交付基线（0.5.0 出口，本节是其易变数的唯一出处）

| 项 | 值 | 证据 |
|---|---|---|
| **版本锚点** | `[workspace.package] version` = **`0.5.0`**（`0.3.0` → `0.5.0` bump 已落，O1 要求达成）；`Cargo.lock` 里 **17 个 `jpa-*` 包全部同步为 `0.5.0`**，逐 `[[package]]` 块校验「非 0.5.0 者 = 0 个」，无半 bump | `Cargo.toml:13`；`Cargo.lock` |
| **门禁轮（Stage B，唯一权威）** | `docs/reports/evidence/20261201T095850Z/`：`scripts/quality-gate.sh --offline --no-poc` ⇒ `01-fmt` / `02-check` / `03-clippy` / `04-test` / `05-build-release` / `06-poc-fmt` / `07-poc-clippy` / `08-poc-test` / `09-poc-01` / `15-redact-scan` **全 PASS**；`10/11/12/16/17/18/19` + `14-console-sync` 按 `--no-poc` SKIPPED（计划 §11「Stage B 不重跑 PoC」），`13-baseline` 需 `--baseline`、`20-fuzz-smoke` 需 `--fuzz` ⇒ 按设计 SKIPPED 留痕。时效三行 `latest_code_mtime=1796117887` / `archive_started=1796119131` / `src_digest=8e3ee276ae9ac62f` → **`证据时效=FRESH`、`结论=PASS`** | `summary.txt` + `index.md` |
| 门禁轮 Git 状态 | HEAD 仍为 **`25ce913`**（= commit #1，分支 main），该轮起测时工作树 **374** 个未提交变更；本清单定稿时（commit #2 前实测）为 **406** 个（构成：`tests` 165 / `crates` 88 / `docs` 78 / `fuzz` 62 / `scripts` 8 / `poc` 2 + `Cargo.toml`/`Cargo.lock`/`.gitignore`）。**commit #2 = Stage B 交付态**（已落：`8229b95`）；自指限制同 Stage A——记录 `8229b95` 的这次编辑只能随它的下一个 docs-only 提交入库（已落：`94795aa`）；**再往后的 docs-only 提交不再回填哈希**，改用 `git log --oneline` 自查（⇒ §7 **PD-7**） | `summary.txt`「工作树状态」行 + `git status --porcelain \| wc -l` |
| **判定是否仍覆盖当前代码** | **覆盖**：定稿时重算 `src_digest` 仍为 **`8e3ee276ae9ac62f`**（与门禁轮、`P3B456F` 一致）。需要解释的是 mtime——有 13 个文件 mtime 晚于归档（其中 2 个在 `crates/` 下），因为文档批量改写是整份重写；内容未变 ⇒ 不构成 `EVIDENCE_STALE`。这正是 PD-3「内容哈希优先于 mtime」在本轮的实际作用（⇒ §7 **PD-6**） | 上面的 `find … \| shasum` 一条命令（口径 = `scripts/quality-gate.sh` 的 `src_digest()` 本体，实测覆盖 240 个文件） |
| **测试总量（Stage B 交付态）** | 主 workspace **1 403 passed / 74 个测试目标 / 3 ignored / 0 failed**（Stage A 交付态 1 144 / 63 ⇒ **+259 用例 / +11 目标**）；poc workspace **336 passed / 21 个测试目标**（Stage B 未增删 PoC 用例） | 同轮 `04-test.log` / `08-poc-test.log`，按 **§1.2 固定四式**聚合（定稿后又对 `POST-DOCS-VERIFY-P3B7-test.log` 重跑四式，得到同一组 1 403 / 74 / 3 / 0） |
| **夹具与自校验** | `tests/fixtures/INDEX.csv` **52 行**（表头 + 30 GD-S + 6 GD-V + 15 其它）；定稿时实跑：`bash tests/fixtures/scripts/verify.sh --index` → **断言 170 条全部通过**；`bash tests/fixtures/scripts/verify.sh`（全量模式）→ **断言 338 条、退出码 0**（D-36 暴露的两模式覆盖面不一致已闭合） | 两条命令的实时尾行输出；口径登记 `tests/fixtures/README.md` §4.4 / §4.5 / §4.6 |
| **fuzz 基线（Stage B）** | 三目标 `parser-jfr` / `parser-gc-log` / `parser-thread-dump` 各实跑 **132 s**（`-max_total_time=130`，见 D-38 的 flag 更正），exec **972 / 2,661 / 19,519**，**零新崩溃**；9 处崩溃处置全部转写为 **14 条回归用例**（D-40） | `docs/reports/fuzz/P3-Fuzz-基线.md` §3.1/§6、`docs/reports/fuzz/P3-Fuzz-复跑证据.txt` |
| 跨 target 核查（**不构成 Linux/Windows 结论**） | `x86_64-apple-darwin --workspace --all-targets` 退码 **0**（17 个自有 crate 全进入）；`x86_64-pc-windows-msvc` 退码 **101**（`libsqlite3-sys` build script 需目标平台 C 工具链）；`x86_64-unknown-linux-gnu` **不可执行**（本机无该 target std 且离线，E0463） | `docs/reports/evidence/POST-DOCS-VERIFY-P3B7-CROSSCHECK.txt`（⇒ §0 O4 更正、§5 **D-44**、风险 **R-40**） |
| 文档定稿后的复验（Stage B） | `P3B456F`：`fmt=PASS` / `clippy=PASS(rc=0)` / `test=PASS(rc=0)`，`src_digest_start == src_digest_end == 8e3ee276ae9ac62f` → **FRESH**，用例集合对 `P3B456` 基线 **1 403 → 1 403 / 全名差异 0 行 / 叶子名差异 0 行 → EQUIVALENT**；定稿后再跑的 `P3B7` 见下一行 | `evidence/POST-DOCS-VERIFY-P3B456F.txt` 及其 `-test.log` / `-clippy.log` / `-names*.txt` / `-leaf*.txt` |
| 定稿后终验（commit #2 前） | 新 TAG `P3B7`（基线 `POST-DOCS-VERIFY-P3B456F-test.log`），由 `scripts/verify-increment.sh` 产出；结果与用例名集合判定写入该文件头部，本行只登记「已执行 + 文件位置」 | `evidence/POST-DOCS-VERIFY-P3B7.txt` 及其 `-test.log` / `-clippy.log` / `-names*.txt` / `-leaf*.txt` |
| **体积与磁盘读数（定稿时实测）** | `tests/fixtures/` = **26 MB**（`gclog` 12 MB / `jfr` 12 MB / `threaddump` 700 KB），相对计划 §6 的采集上限 **6 GiB** 余量 3 个数量级 ⇒ 该硬约束**未构成瓶颈**；但本机数据卷可用空间实测 **9 GiB / 已用 96%**，与计划 §13 写的「磁盘可用约 29 GiB」**不符**（本行是该数唯一出处，会随本机使用漂移 ⇒ §5 **D-49**、风险 **R-37**） | `du -sh tests/fixtures`；`df -g .`（同一盘点两次读数见 D-49） |

### 1.2 计数口径（计划 §11 的固定四式，逐字采用；本段是 §1.1 所有测试数字的算法）

四个数字一律由下面四条命令从同一份日志算出，**不允许改用 `test result` 行求和**（Doc-test 目标也输出 `test result:`，求和会把目标数与用例数混在一起）：

```bash
LOG=docs/reports/evidence/POST-DOCS-VERIFY-P3B7-test.log
grep -cE '^test [^ ].* ok$' "$LOG"          # passed  → 1 403
grep -cE '^test [^ ].* FAILED$' "$LOG"      # failed  → 0
grep -c '^test result: ok' "$LOG"           # 测试目标 → 74
awk '/^test result:/{s+=$8} END{print s+0}' "$LOG"   # ignored → 3
```

`ignored = 3` 的三项构成（计划 §11 要求逐项交代，不接受「3 个忽略」这种无法核对的写法）：

1. `cli_end_to_end_latency_matches_the_recorded_baseline`（`crates/app-cli/tests/perf_baseline.rs`）——需独占机器且显式选 profile，由 `scripts/baseline.sh` 的门禁步骤 `13-baseline` 以 `-- --ignored` 调用；
2. `kernel_type_operations_are_measured_and_written_to_csv`（`crates/kernel` 微基准）——同上，需独占 CPU；
3. `crates/kernel/src/procres.rs - procres::CountingGlobalAllocator (line 231)`——```` ```ignore ```` doctest，是文档示例而非可执行用例。

**跨轮可复现性不以计数相同为准**，而以「用例名集合 diff」为准（计划 §11 明确口径）：`scripts/verify-increment.sh` 输出全名差异 / 叶子名差异 / 总数三段，判定为 `EQUIVALENT` 或 `DRIFT`，`DRIFT` 必须逐条归因后才可继续。该公式已在基线日志上验证过（§5.1 末行）。

**代码内容哈希（判定证据是否覆盖当前代码，与上一段的用例集合判定互补）**：

```bash
find crates poc -type f -name '*.rs' -path '*/src/*' -not -path '*/target/*' \
  | LC_ALL=C sort | xargs shasum -a 256 | shasum -a 256 | cut -c1-16   # → 8e3ee276ae9ac62f（240 个文件）
```

该公式就是 `scripts/quality-gate.sh` 的 `src_digest()` 本体（定稿时复算得同一值，⇒ §1.1）；**它只看 `*/src/*.rs`**，`tests/` 与夹具不在内——这是 §7 PD-6 记下的已知缺口，所以必须与上面的用例集合判定一起看才构成完整结论。

## 2. 工作包一览

### Stage A（P2 收口 + 入口门禁，**已完成** → commit #1 `25ce913`）

| 项 | 内容 | 状态 |
|---|---|---|
| S-A1 | POC-07 门槛进代码（D-11 关闭）+ R-28 ≥20 样本复测 + 臂序反序控制 | **DONE**（`POC-07-实验报告.md` §9.6） |
| S-A2 | 门禁证据时效自检（`latest_code_mtime` / `archive_started` / `src_digest`） | **DONE** |
| S-A3 | POC-03 JFR record 解码 + 四层交叉验证 + JDK8 实测 → ADR-005 | **DONE** |
| S-A4 | POC-08 大规模处理（S0~S4，§11.3 十项 / §11.4 六条） | **DONE** |
| S-A5 | POC-11 GC 九项 + 线程八项 + 死锁环证据 + §14.3 虚拟线程最小验证 | **DONE** |
| S-A6 | POC-15 egui 四页离屏渲染 → ADR-006 | **DONE** |
| S-A7 | 门禁步骤 `16~19` 接入 + 含 PoC 实跑的唯一门禁轮 + 归档 | **DONE**（轮 `20261201T010852Z`，16 PASS + 1 SKIPPED，`证据时效=FRESH`） |
| S-A8 | P2 清单 §8/§10 回写 + 风险表更新 + commit #1 | **DONE**（commit `25ce913`） |

### Stage B（WP-P3 数据侧，**已完成**：B-1~B-6 全部交付，完成记录见 §5.1~§5.4）

> 本表的「名称」列一律取 `JPA-09-002` §8 的官方包名（首轮曾自拟一套描述性别名，与官方在 008/010/011/015 四项上产生**事实性冲突**，⇒ **D-43**）；「本轮实际展开范围」列才是本层的验收口径，不拿来自改包名。

| WP | 官方名称（`JPA-09-002` §8） | 本轮实际展开范围 | 状态 |
|---|---|---|---|
| 001 | 文件识别与导入 | 完整性探测 + 导入登记（Asset/Source/Dataset）+ 导入回执 | **ACCEPTED** |
| 002 | 解析任务编排 | 任务创建/进度/取消/错误恢复/结果登记 + CLI `data` 命令组 | **ACCEPTED** |
| 003 | JFR Parser | record 级自研解码（接 ADR-005）+ 四层交叉验证 + 黄金计数对账 | **ACCEPTED** |
| 004 | JFR 元数据与事件规范化 | 八类事件→统一模型 + 落库写路径 + `Unsupported` 显式表态 | **ACCEPTED** |
| 005 | JFR 时间线 | 排序/过滤/分组/时间范围查询 + 跨 chunk 单调 + 边界舍入记账 | **ACCEPTED** |
| 006 | GC Log Parser | Unified/Legacy 两代格式×六份真实 JDK/收集器矩阵 | **ACCEPTED** |
| 007 | GC 事件规范化 | 周期/Pause/Heap/Collector 四类落位 + 与 `expected.yaml` 逐数字对账 | **ACCEPTED** |
| 008 | **基础 GC 分析**（GC 次数/耗时/频率/暂停时间/堆变化） | 本轮不启动：分析引擎属 `JPA-04-006`，与 007 的归一化边界已在 README 声明 | **属下一轮**（O2） |
| 009 | Thread Dump Parser | 线程/状态/堆栈/**锁信息**解析 + 单次 dump 候选边界 | **ACCEPTED** |
| 010 | **线程关系模型**（等待关系 + 锁拥有关系） | 本轮不启动；009 只产出逐线程锁记录，不建实体关系图 | **属下一轮** |
| 011 | **死锁候选检测**（等待图 + 循环等待） | 本轮不启动；009 交付的是可从锁记录**重建**环的证据与「只出候选」闸门，不是图算法 | **属下一轮** |
| 012 | JVM 概览页面 | 本轮不启动 | **属下一轮**（受 ADR-006 D1/D2/D3/D7 约束） |
| 013 | GC 分析页面 | 本轮不启动 | **属下一轮** |
| 014 | 线程分析页面 | 本轮不启动；锁证据在产品层如何呈现「候选 vs 结论」待本包 | **属下一轮** |
| 015 | **MVP 报告生成**（JSON + Markdown） | 本轮不启动（`report` crate 拆分也不在本轮，计划 §13） | **属下一轮**（受 ADR-006 D6/D8 约束） |
| — | parser 四 crate 重构（O3）+ `MvpWorkload` 十 mode + GD-S01~S10 + GD-V1~V6 入库 + fuzz 三目标 | **均已完成**（⇒ §5.1~§5.4） | `JPA-09-003` §4.5/§5.3、`JPA-08-004` §5、`JPA-09-001` §19.3 |

被更正的旧别名去向（避免“名字改了、工作丢了”）：首轮写在 010 位的「数据集导入体验（CLI 端到端）」已随 **WP-P3-002** 交付（`data import` / `data inspect` 13 个 CLI 用例）；写在 011 位的「数据质量与可追溯性产品化」不单独成包，由 **003/004/006/007** 的 provenance 与质量记录承接（P2 的 `JPA-WP-P2-012` 框架之上）。

## 3. 入口门禁 PoC 结论（`JPA-09-004` §24.2 八项）

| PoC | 结论 | 范围声明 | 报告 / 决策 |
|---|---|---|---|
| POC-01 执行模型 | PASS | §4.6 五条全过 | `POC-01-实验报告.md`、ADR-001 |
| POC-02 JVM 环境 | PASS_WITH_LIMITATIONS | 容器与多用户维度 `UNAVAILABLE`（R-18） | `POC-02-实验报告.md`、ADR-003 |
| POC-06 统一事件 | PASS | 含 C5 计数自洽修正（R-17） | `POC-06-实验报告.md`、ADR-002 |
| POC-07 存储选型 | PASS_WITH_LIMITATIONS | R-28 已关闭（§9.6 隔离协议）；R-22 Arrow/Parquet 两臂 `NOT_COMPARABLE` | `POC-07-实验报告.md` §9.2/§9.6、ADR-004 |
| **POC-03 JFR 解码** | **CONDITIONAL** | §6.5 六条：5 PASS + 1 NOT_RUN（第 4 条大文件流式移交 POC-08 口径）；四层交叉验证中**仅层 (4) 字节级 golden 是独立证据** | `POC-03-实验报告.md`、**ADR-005**（D1~D8） |
| **POC-08 大规模处理** | **PASS** | §11.4 六条全过；S0~S4 达成；**净损失发现**：8 worker 比 1 worker 慢 1.7~2.0× 却烧 12× CPU 秒 | `POC-08-实验报告.md` |
| **POC-11 分析引擎** | **PASS** | §14.4 五条全过；3 个死锁环与 JVM 自报 11/11 一致；`RUNNABLE ≠ 正在执行 CPU` 以断言落代码 | `POC-11-实验报告.md` |
| **POC-15 大规模渲染** | **PASS** | §18.5 五条全过；**只验 §18.2 八页中的四页、§18.4 九项中的四项**，火焰图/对象图 NOT_RUN 不外推 | `POC-15-实验报告.md`、**ADR-006**（D1~D8） |

**入口门禁判定**：八项结论齐全 → P3 可开工。两项带范围限制（POC-03 的第 4 条门槛、POC-15 的超大图形）以限制披露而非外推处理。

### 3.1 ADR 索引

| ADR | 主题 | 状态 |
|---|---|---|
| ADR-001 | 执行模型（专用线程池） | ACCEPTED |
| ADR-002 | 统一事件模型 | ACCEPTED |
| ADR-003 | JVM 环境与能力探测 | ACCEPTED |
| ADR-004 | 存储分层与选型 | ACCEPTED（§9 编号更正：原预留 005 给存储复审，现 JFR 占用 005，存储复审改用 007） |
| **ADR-005** | **JFR 解析策略**（自研主路径 / 外部通道三态 provenance / `(chunk, type id)` 键 / 表摘要复用 / 非法输入三分类 / JDK 能力矩阵 / 验收绑独立证据 / 回归门槛） | ACCEPTED（待用户复核） |
| **ADR-006** | **egui 渲染策略**（离屏可测视图层 / 真虚拟化 / 窗口化数据源 / 视口过滤 + 必做聚合降采样 / 帧内零分析门禁） | ACCEPTED（待用户复核；**火焰图与对象图不在决策范围**） |

## 4. 0.5.0 出口判定

本节在 **Stage B 出口**已填完（计划 §14 第 12 步）。判定框架在 Stage A 就立住，
结论一律指向可复算证据（§1.1）而不是描述性断言：

| 判定项 | 依据 | 结论 |
|---|---|---|
| 八项 WP ACCEPTED（001/002/003/004/005/006/007/009） | `JPA-09-002` §16.2 八项证据 + `docs/reports/acceptance/WP-P3-*/README.md` | **ACCEPTED 8/8**——8 份 README 各自逐节给了代码版本 / 构建 / 用例名与计数 / 数据版本 / 环境 / 性能 / 已知限制 / 结论；用例名与数字已逐条进 `JPA-P0-003-追溯矩阵.md` §3.3（**10 个数据行**（8 WP + Fuzz 基线 + 架构守护），引用的 **91 个用例名全部在归档 `POST-DOCS-VERIFY-P3B456F-test.log` 里实存**；计数规则的唯一出处在该节开头，⇒ **D-53**） |
| DoD-1：GD-S01~S10 覆盖 10 个 MVP 验收场景 | `JPA-09-001` §19.3；`tests/fixtures/scripts/verify.sh` 两类断言全绿 | **达成（仅在本机采集的样本集上）**：定稿时实跑 `bash tests/fixtures/scripts/verify.sh --index` **170 条断言全过**、全量 `bash tests/fixtures/scripts/verify.sh` **338 条断言 / 退码 0**（数字唯一出处见 §1.1）；额外 GD-V1~V6 支撑 WP-P3-006 的多版本矩阵（⇒ D-36）。**两项限制**：① 样本全部来自 macOS arm64 JDK 21 + Rosetta JDK 8，不是兼容性矩阵（⇒ R-38 / R-26）；② **JFR 一类载体只有 JDK 21 一个版本**，因为 JDK 8 的 JFR 是 v0.9 且属商用特性，按 **D-48** 显式 UNSUPPORTED——所以「10 场景 × 三件套」在 JDK 8 臂上实际只有两件 |
| DoD-2：解析产物可逐记录回溯 | `JPA-07-004` §15；`located/unlocated` 显式计量 | **达成**：`crates/parser-core/src/ir.rs` 的 `SourceReference` **10 字段**（source_id / file_id / byte_offset / byte_length / record_index / parser_id / parser_version / format_version / options_fingerprint / producer）逐记录随产物落库；`import_pipeline.rs` 的 `SinkSummary::located / unlocated / distinct_locations` + `fully_traceable()` 把「多少行能回溯 / 多少行不能」做成必须显式上报的计数；`crates/application/tests/import_e2e.rs` 钉住了「`located + unlocated == records`」与「主路径切自研后 `unlocated` 仍等于总行数 ⇒ 偏移未落库」两个方向。**不隐瞒**：回落外部工具的事件仍计入 `unlocated`（这是真实能力边界而不是 bug） |
| 版本 bump | `[workspace.package] version` `0.3.0` → `0.5.0` | **已完成**：`Cargo.toml:13` = `0.5.0`，`Cargo.lock` 里 **17 个 `jpa-*` 包全部同步**（非 0.5.0 者 0 个）；门禁轮 `20261201T095850Z` 就是在 bump 后的代码上跑的（`05-build-release=PASS`） |
| 体量不超上限 | 计划 §13：Stage B 新增 11 000~18 000 行 Rust + ~1 500 行 Java；超限记 IN_REVIEW 并拒判 0.5.0 | **未超限（14 920 行）**。算法与可复算命令：`git diff --numstat -M 25ce913 -- crates fuzz` 取非 rename 的 `.rs` 新增行 = **31 555**（`crates/*/src` 24 286 + `crates/*/tests` 7 199 + `fuzz/*.rs` 70），减 §5.1 已登记的搬迁体量 **16 635** ⇒ **14 920 ∈ 11 000~18 000**。11 个 `git mv` 文件只计改动行（+64 / −94），37 个二进制夹具文件 numstat 返回 `-` 而跳过。Java 侧 `MvpWorkload.java` **+144 / −6**，不是计划预设的 1 500 行（⇒ **D-41**）；不计入 Rust 体量的另有 fuzz 语料 3 724 行与配置/脚本 795 行 |
| 七个分析/UI WP 不在本轮 | 计划 §0 本轮边界；不得留空，已在 §2 逐行标注 | 已声明（O2；§2 Stage B 表用 `JPA-09-002` §8 官方名 008/010/011/012/013/014/015 逐行标「属下一轮」并交代本轮交付到哪一步） |
| 兼容性矩阵缺口 | 计划 §11：JDK 11/17/25 与三平台一律记限制，不写成通过 | 已声明并**加严**：原本只打算记「运行时未验证」，实测发现 **连 workspace 级交叉编译产物都拿不到**（Linux 无 target std 且离线不可补；Windows 在 `libsqlite3-sys` 的 native C 依赖处断）⇒ **D-44** / **R-40**，R-26 **不宣布收窄** |

### 4.1 0.5.0 结论

**PASS_WITH_LIMITATIONS（依 `JPA-09-005` §2.1，允限通过；不为凑 PASS 反复重测，PD-4）**：
八项数据侧 WP 均 ACCEPTED，DoD-1 / DoD-2 均有可复算证据，体量未超限。
四个必须随版本一起说出来的限制（不是形式上的「已知限制」小节）：

1. **兼容面**：所有结论只在 macOS arm64（JDK 21）+ Rosetta x86_64（JDK 8）上成立；
   Linux / Windows 连交叉编译产物都未获得（D-44 / R-40），JDK 11/17/25 未覆盖（R-13）；
   JDK 8 臂还**不包含 JFR**（v0.9 显式 UNSUPPORTED ⇒ **D-48**），且无绑核能力使性能类
   数字只能附带环境披露（**D-47**）。
2. **能力面**：本轮只交付「采集 → 解析 → 规范化 → 入库 → 时间线查询」，**七个分析/UI
   WP 未启动**，因此 0.5.0 不是用户可见的分析产品（O2）。
3. **因果面**：根因/关联结论仍受 P2 闸门约束（`JPA-01-011` 的因果推断需多源对齐），
   本轮只保证「证据可回溯」而不是「归因正确」。
4. **工具链面**：fuzz 基线依赖 nightly + libFuzzer，且 libFuzzer 对不认识的 flag
   只告警不报错（D-38）——门槛能造假而不会报错，已用两道自检堵上但不能保证下次仍成立（R-39）。

### 4.2 遗留项处置（入口清单 → 出口状态）

1. ~~Stage B-1 parser 四 crate 拆分（含 re-export 兼容层与架构守护禁边），搬迁后用例名集合 diff 必须为空。~~ **已完成**（⇒ §5.1；集合等价判定 EQUIVALENT，叶子名 diff 0 行）。
2. ~~Stage B-2 `MvpWorkload.java` 十 mode + `collect-scenarios.sh` + GD-S01~S10 入库（`JPA-09-001` §19.3 的 10 个 MVP 验收场景）。~~ **已完成**（⇒ §5.2；十 mode 入库 + GD-V1~V6 额外覆盖矩阵，采集脚本六类根因修复见 D-33/D-36）。
3. ~~Stage B-3~B-6 WP-P3-001~007/009 实装 + fuzz 三目标基线与语料。~~ **已完成**（⇒ §5.3 / §5.4；fuzz 首轮未达标已按 D-38 重做并计入偏差）。
4. ADR-005 D6 的 JDK 11/17/25 能力矩阵（R-13 未就位）；ADR-006 D4 的聚合降采样落地。→ **仍未关闭**，且本轮发现它不只是「没做」：没有一台能出交叉产物的机器（D-44）⇒ **R-40**，属 P4 入口前的**环境项**而非编码项。
5. POC-03 §6.5 第 4 条（大文件流式）以 POC-08 口径补判。→ **已完成**（§3 入口门禁第 8 项与 POC-08 报告 S0~S4）。
6. **本轮新增遗留（采集侧）**：Thread Dump 的 `-l` 参数仍未接进正式采集链（`JPA-03-004` 采集适配器的采集参数，不在本轮八个 WP 内）⇒ 不带 `-l` 的 dump 会把「无锁信息」误读为「无锁持有」（D-33 / R-31）。
7. **本轮新增遗留（存储）**：夹具与磁盘的账见 **§1.1「体积与磁盘读数」行**（该数是唯一出处，会随本机使用漂移）⇒ **R-37** / **D-49**；继续扩充夹具前要先算磁盘账。

### 4.3 计划 §13「假设、边界与体量」逐条对账（定稿后审计补，⇒ PD-7）

计划把这一节当作前提写给执行者，但其中有**三项在实测中不成立或发生了偏离**（磁盘预算、Java 体量、
风险敞口分支的适用范围）；**不成立的逐条写出来比“假设都成立”更有用**（否则下一轮会把它们当成已验证事实继续往上传）：

| 计划 §13 的前提 | 实测结果 | 结论 |
|---|---|---|
| 环境不变量：macOS arm64 单机、无网（一律 `--offline`）、无 Docker/Linux 实机、JDK 21.0.2 + 8u202、不弹真实 GUI | 全部成立：两轮门禁均 `--offline`；POC-15 全程离屏渲染不出窗口（ADR-006 D1） | **成立** |
| 磁盘可用约 29 GiB | 实测两位数 GiB（定稿复测 9 GiB / 已用 96%） | **不成立** ⇒ D-49 / R-37，数值以 §1.1 为准 |
| 体量预算：Stage A 约 8 000~14 000 行 PoC Rust；Stage B 新增 11 000~18 000 行 Rust + ~1 500 行 Java，§5 搬迁 16 635 行不计新增 | Stage B 新增 **14 920 行**（算法可复算，⇒ §4）；Java 侧实际 **+144 / −6** 而非 1 500 行 | **未超限**；Java 预算估高 ⇒ **D-41** |
| 风险敞口：若 POC-03 不通过，WP-P3-003 降级为「chunk + 外部工具」并保留 `Unsupported`，此时 0.5.0 只覆盖 GC Log + Thread Dump 两条链路 | **该降级分支未触发**：POC-03 判 **CONDITIONAL**（非 FAIL），自研 record 解码已上主路径，外部 `jfr` 工具降为交叉校验与门控兜底（D-35）⇒ **0.5.0 覆盖 JFR + GC Log + Thread Dump 三条链路而不是两条** | **分支未走，但它的价值留在了代码里**：`Unsupported` + provenance 机制本来就是这个分支的交付物，现已作为常规能力在用（不支持事件不静默丢弃，O7）。需注意：**JDK 8 臂事实上只能跑两条**（v0.9 显式 UNSUPPORTED ⇒ **D-48**），即该分支只在「按 JDK 版本切」这个维度上以较弱的形式兑现了 |
| 明确不做：七个分析/UI WP、`report` crate 拆分、Arrow/Parquet（R-22）、JDK 11/17/25 与三平台运行时矩阵、HPROF/Profile/OTLP | 七项均未偷做，§2 逐行标「属下一轮」并交代本轮交付到哪一步；`report` 仍在 `application`；R-22 两臂 `NOT_COMPARABLE` 结论沿用未变 | **与计划一致** |

## 5. 偏差与差异登记（本轮新增）

| ID | 偏差 | 处置 |
|---|---|---|
| **D-19** | POC-03 判定层曾把两份「仅信息项」样本算作「留下可见问题」，且 `jfr summary` 在 `two.jfr` 上**自身错报**而自研计数正确 | 拆 `structural` / `silent` 双计数并加断言；`compare_counts` 改按 `(chunk, type id)` 键 + 名称聚合 + `describe()` 只打印差异维度；ADR-005 D7 把「JDK 不得当唯一 oracle」写成验收必绑独立证据 |
| **D-20** | 门禁归档步骤日志出现 **0 字节**（`16-poc-03`）：`redact_file` 被以 `in==out` 调用，`sed in > out` 在读取前把文件截断为空 | 改为「先落 `.raw-*.log` 再整份重写」，并让 `redact_file` 在 `in==out` 时直接报错返回；同时把该轮的 `12-poc-07` 判红归因为**外部负载**（load 13.4，A-sqlite 读 p50 4.9×）而非代码回归——见 O8 的负载门 |
| **D-21** | `crates/task/tests/isolation.rs` 的 CPU 池饱和用例在门禁全量并行下竞态失败（`running: 0`） | 改为有界等待 2 s 的轮询断言（连跑 4 次稳定）；属 R-29 第二类（时间敏感断言）的新实例 |
| **D-22** | `.gitignore` 的全局 `*.log` 使 POC-11 的 10 份 GC 日志样本无法入库 | 新增 `!poc/**/fixtures/**/*.log` 例外；PoC 夹具与被分析样本必须可复现，不能只留数字 |
| **D-23** | 门禁步骤 12 的控制台 `[load]` 行被 `tee "$probe"`（无 `-a`）截断抹除；同时默认负载上限 `ncpu/2 = 4` 实测过松。**但本轮仍得以归因**：PoC 自己在 JSON 里记了环境——`POC-07-1000000rows.json` 的 `meta.load_avg_start/end = 3.54 / 3.44`、逐场景 `load_avg_1m = 3.17~3.54`（8 核，≈44% 占用），而同轮 `B-hybrid` 的 `thread-filter` 隔离复测超门槛（191.67 ms）与 `concurrent-read` 隔离复测达标且优于同进程值（119.51 vs 204.72 ms）**方向相反** ⇒ 判红属环境负载与协议口径，不是代码回归 | 改 `tee -a` 并在主基准与每次隔离复测的起/止各写一行 `load(1m)`（PoC 侧原本就有 `meta.load_avg_*`，补的是脚本层的起测前读数）；上限收到 `ncpu/4`（**该上限随后被 D-26 推翻：load average 在 macOS 上与 CPU 争用脱钩，主门改用 busy%**）并让**隔离复测也过负载门**，不达标时整步记 DEFERRED（rc=4）而非判红。该轮不作交付证据，改名 ABORTED 保留（作废理由与本轮仍成立的结论见该目录的 `ABORT-REASON.txt`） |
| **D-24** | `crates/task/src/worker.rs` 的 `worker_host_cancels_by_task` 在门禁全量跑下**竞态失败**（已两次：`ABORTED-20261130T230505Z`、`20261201T004220Z`）：用例向 **1 线程**的 CPU 池提交 `heavy_work(1_000)`（微秒量级），worker 常在主线程调 `host.cancel()` 之前就把作业跑完，而 `JobHandle::cancel()` 对已结束作业按设计返回 `false` ⇒ `assert!` 红。前一轮已出现但只当作“环境干扰”而未修，属 **R-29 时间敏感断言的第四例**（也是唯一一例在 `src/` 本体里的） | 把断言从「赌调度」改成确定成立：作业体先用 channel 通知“已开始”，再轮询 `cancel` 直至置位 ⇒ 主线程 `cancel()` 时 `is_finished()` 必为 false。修后单测连跑 20 次全绿，并在 §1 所指归档轮的 `04-test.log` 里重新转 PASS（全量并行下才是真验证） |
| **D-25** | GD-S10 `longrun` 的 600 s 窗口与 `tests/fixtures/README.md` §5 的 5 MB 入库上限冲突：按 GD-001 实测 `profile` 在 30 s / 6 worker 下就已是 651,633 B，10 分钟会到 10 MB 量级 | 长窗口样本一律改用 `settings=continuous`（火焰图类断言交给 GD-S02 短场景），口径写进 §4.4 与 `meta.yaml.sampling_settings`；采集脚本保留**体积门**，仍超限则拒收不入库（而不是静默 gzip 出一个导入器读不了的样本） |
| **D-26** | **负载门的测量口径选错**（O8 / D-23 定的上限）：`load(1m) ≤ ncpu/4 = 2` 在本机**不可满足**——2026-12-01 实测 `vm.loadavg = 2.10` 时 `iostat` 给出 `%idle = 86~87`、`top` 第二次采样 `%idle = 88.16`，前五名 CPU 消费者合计不足 1 核。macOS 的 load average 含不可中断/IO 等待线程且衰减慢，不是 CPU 争用的好代理 ⇒ `12-poc-07` 等了 15 分钟仍只能记 DEFERRED（本轮即如此） | `wait_quiet` 改以 **busy% = 100 − %idle ≤ 25** 为主门（macOS 走 `top -l 2 -n 0 -s 1`，Linux 走 `/proc/stat` 两次采样），`load(1m) ≤ ncpu/2` 降为风暴兜底并继续记录，同时把起测前的 `ps -Aceo pcpu,comm -r` 前六行写进探针日志做归因。**这不是为了凑绿放宽**：r2 那次污染源自门禁自己的 `poc-08`（630.9% CPU），在 busy% 口径下同样会被挡下；换口径的完整依据与两组实测数字记在本行。新门生效后，§1 所指归档轮的 `12-poc-07.log` 已能起测并判绿 |
| **D-27** | **`parser-core` 装不下内置解析器清单**：`JPA-09-003` §4.5.1 把「Parser Registry」列为 `parser-core` 职责，但 P2 的 `ParserRegistry::with_builtin_parsers()` 直接 `new` 三个具体解析器（`registry.rs:50-52/65-67/741/744`）。拆成四 crate 后这条边变成 `parser-core → parser-jfr`，而三个解析器又必须依赖 `parser-core` 拿 trait ⇒ **循环依赖，cargo 直接拒绝**（不是写法偏好，是硬约束） | 清单上移到组合根 `data-format`（它同时依赖 core 与三个解析器，方向合法），用 extension trait `BuiltinParsers` 把同名关联函数挂回 `ParserRegistry`，调用写法 `ParserRegistry::with_builtin_parsers()` 不变。**代价**：使用方需 `use jpa_data_format::BuiltinParsers;` 把 trait 带入作用域（Rust 硬约束）⇒ 改了 `data-access/src/import_pipeline.rs` 与 `data-format/tests/fixtures_real.rs` 各 1 行，与计划 §5「唯一调用方 `crates/data-access` 不需改动」**不符**，故登记；新写的代码共 4 行（`verify-parser-move.py` 的 NEW 分类），`registry.rs` 相应裁掉 39 + 47 行 |
| **D-28** | `JPA-09-003` §6.1 的 `parser-jfr` 模块树明列 `parser.rs`（解析器入口）与 `format/constant_pool.rs`，而计划 §5 的展开清单八项里含 `constant_pool.rs` 却**不含 `parser.rs`**——两处清单不完全一致 | `parser.rs`（解析器入口 + `Parser` trait 四元接口）**本轮就建**，它是 §6.1 明列项，只是计划清单漏写；`constant_pool.rs` **不建空壳**——Stage A 交付态根本没有常量池解码（record 级解码住在 `poc/poc-03-jfr`），建空文件只会造出 `dead_code` 与假完成，随 **WP-P3-003** 实装时新建（同一轮内闭合，不是遗留到下一轮） |
| **D-29** | §6.1 的目录形态是 `format/ decode/ normalize/` **三级子目录**，计划 §5 给的是**平铺八个文件** | 按计划执行平铺。理由：Stage A 的代码是按「阶段函数」而不是按「decode/normalize 分层」组织的，硬套三级子目录会造成逐块重写（新写 import 与函数签名），直接违反同一节的「只改路径与可见性」。层级语义改由每文件首行的 `//!` 职责注释 + `JPA-07-004` 小节号承载 |
| **D-30** | 用例**全名**在搬迁后必然变化：三个解析器的 `tests` 模块以 `include!("tests.rs")` 拼回 crate 根（这样块内 `use super::*` 仍指向 crate 根，断言与夹具一行不改），模块路径从 `jfr::tests::X` 变成 `tests::X`；两条 builtin 用例从 `registry::tests::*` 变成 `builtin::tests::*` | 计划 §5 的「集合 diff 为空」按**叶子名多重集 + 总数**判定，并要求全名差异逐条可归因。本轮：叶子名差异 **0 行**、总数 1 144 = 1 144、全名差异 172 行 = **86 对**（84 对是 `tests::` 前缀、2 对是 `builtin::`），无一条是行为变化 |
| **D-31** | 跨文件后「同文件内可见」的私有项不再可见 | 批量提 **129 行可见性**：59 个 `pub(crate) struct` 的字段、22 个 impl 方法、`build_confidence_limit` / `EVENT_PREFIXES` / `collect_usages` 三个函数、`JfrParser` 的三个字段；`input.rs` 的 `sha256_hex` / `truncate_text` 由 `pub(crate)` 升为 `pub`（各补 2 行 doc）；三个只含 `pub(crate)` 项的模块（`stack_trace` / `detector` / `normalizer`）的 glob 重导出降为 `pub(crate) use`。**未改任何表达式与控制流**，129 行的清单即 `verify-parser-move.py` 的 `vis` 分类输出 |
| **D-32** | P2 清单 §1 把成员清单标为「14 个」而只列出 **13 个名字**（`git ls-tree HEAD crates/` = 13）⇒ 计划 §5 的「成员断言 14 → 18」继承了一个不存在的基数 | 架构守护不抄这两个数字，改为「**名单集合与实际成员相等 + 数量 17**」（13 + 4）。`crates/*` 是 glob 成员，集合相等能堵住「新建目录静默进图」与「删包但名单未改」两个方向；计划里的 18 按此理解为「+4」而非绝对值 |
| **D-33** | **R-31 的归因错了**（`JPA-P0-技术风险登记表.md` R-31 行已引用本行）：POC-11 当时把「`Locked ownable synchronizers` 拿不到」归给 **jcmd 与 jstack 两个工具**，但两组样本**同时**变了工具与 `-l`，变量未隔离。`tests/fixtures/README.md` 当时还把口径写成「ownable 由 jcmd/jstack 决定」——这是**文档假口径** | Stage B-5 固定**同一进程**只改标志做四路实测：`jcmd Thread.print` 0 / `jcmd Thread.print -l` **13** / `jstack` 0 / `jstack -l` 13 ⇒ 决定因素是 **`-l`** 而不是命令。风险实质不变（不带 `-l` 的 dump 会把「无锁信息」误读为「无锁持有」），但采集约束改写为「至少一路带 `-l` 并在 dump 头部记来源命令」；`MvpWorkload.expected.yaml` / `collect-scenarios.sh` 里「`jcmd Thread.print -l` 给 0 处」也是首轮 `^Locked` 顶格锚定的计数 bug，一并修正 |
| **D-34** | WP-P3-003 的 CLI 退出码有**两份真相**：`inspect` 用 6 表示「数据质量不达标」，`import` 用 11 表示同一件事（同一判据两个出口） | 单源化为 `InspectReport::exit_code()`，两个命令共用；否则文档、测试与用户看到的退码会各自漂移 |
| **D-35** | 计划 §5 的「用例名集合 diff 为空」只适用于 B-1 的**纯搬迁**。B-4 把 JFR 主路径切到自研解码后，P2 遗留的 `import_e2e` / `fixtures_real` 断言建立在「事件数取自 `jfr` 工具输出」这一旧契约上，必须改契约；而多 chunk / 越界 chunk 这类形态在真实夹具里拿不到，需要合成 | 判据从「diff 为空」改为「**差异逐条可归因**」：新增 `crates/parser-jfr/src/native/synth.rs` 夹具模块（只为造出计划 §8 点名要求的四个形态：golden / unsupported / provenance / sequence），受影响断言按新契约重写；P3B1 的「0 行差异」仍单独承担「纯搬迁」证明，两者不混用 |
| **D-36** | 计划 §6 的夹具清单只有 **GD-S01~S10**，但 WP-P3-006 验收的是「GC Log **多版本 × 多收集器**适配矩阵」——只有 JDK 21 G1 一种日志就无法验收，而 JDK 8 Legacy 也没有任何现成样本 | 新开 **GD-V1~V6** 段（6 份真实采集：8u202/x86_64 Parallel+G1、21/arm64 Parallel+ZGC+Shenandoah+Serial）+ `tests/fixtures/scripts/collect-gc-variants.sh`，口径写进 `tests/fixtures/README.md` §4.6。**代价**：首轮 `meta.yaml` 漏写 `file:` / `expected:` 两个键，`verify.sh` 全量模式直接 6 项红（`--index` 模式却全绿）——两个模式覆盖面不一致由此暴露出来，已补齐两个键并在 README 里分开记录 |
| **D-37** | R-29（时间敏感断言）**第五例**，也是第二例在 `src/` 本体里：`crates/task` 的用例同时断言「状态 CANCELLED」与「进度 100%」，而两者按设计互斥（取消后不再推进度），胜负取决于调度时机 | 改为两条同步钉死用例（进度假设与取消状态各自确定成立），不靠 `sleep` 抹平。累计五例说明这类断言需要 lint 级守护而不是逐个修 |
| **D-38** | **计划 §10 的「每目标 ≥120 s」首轮并未真正满足**：执行时用的 `-duration=130` 在这个 libFuzzer 构建（libfuzzer-sys 0.4.13 / rustc 1.97.0-nightly）里**不存在**，而 libFuzzer 对不认识的 flag **只告警不报错** ⇒ 三目标全是因为崩溃才退出（会话目录 16:41:07 建，crash 现场 16:42:05 / 16:42:07 / 16:42:12 ⇒ 单目标只约 58 / 2 / 5 s），而报告按意图写了「各 130 s」 | 改用 `-help=1` 实测存在的 **`-max_total_time`**；`run_fuzz_smoke()` 加两道自检：日志出现 `unrecognized flag` 直接判红、`date +%s` 差量测到的实跑秒数 < 要求秒数（且非崩溃退出）也判红——否则「跑了多久」这句话永远可以是假的。≥120 s 门槛由**修复后复跑**满足，`docs/reports/fuzz/P3-Fuzz-基线.md` §3.1/§6 同时更正首轮口径 |
| **D-39** | 计划 §10 的「种子 = GD-S 真实样本 + P2 损坏负例」在**体积**上不成立：真实 JFR 夹具是 255 KB~4.3 MB，而 libFuzzer 会**直接丢弃**大于 `-max_len` 的种子——不切片的话「每目标 18 条」实际是 **0 条** | 统一 `head -c 65536` 切片，并要求切片窗口内仍保留被破坏的字段。去重守卫因此抓到 **2 条假种子**：C-13 的位翻转点在偏移 390 980（被切掉）⇒ 与母本逐字节相同；`10-held-by-no-number` 与 `01-gds06-jcmd` 相同，根因是**全仓真实夹具里没有 JDK 8 内联 `held by thread N` 写法**（`grep -rln` 为空）⇒ 两条改为按行改写的构造样本，并在 `fuzz/corpus/README.txt` 逐条标注来源与变换 |
| **D-40** | 崩溃修复面比首轮现场大得多：首轮 3 个 panic → 修 5 处溢出；**反证过程**又暴露 `chunk.rs:779`（严格视图）、`sink.rs:101`（四解析器共用汇聚点）、`normalizer.rs:247` / `native/records.rs:176`（把声明 `chunk_size` 当真实长度写进 `SourceReference::byte_length`）、`detector.rs`（日期形状行被收成 `VM_METADATA`）；**修复后复跑再报 2 个新崩溃**（`parser-gc-log/grammar.rs:240` 字符边界、`parser-thread-dump/grammar.rs:298` 未闭合 `[`） | 合计 **9 处**处置（7 溢出/越界 + 2 造假）全部转写为回归用例：`parser-core/tests/fuzz_regressions.rs` 5 条、`parser-jfr/tests/fuzz_regressions.rs` 3 条、`parser-thread-dump/tests/fuzz_regressions.rs` 4 条、`parser-gc-log/src/tests.rs` 2 条。**结论纪律**：「修完首轮崩溃」不等于零崩溃——只有 `-max_total_time` 生效的复跑才算；`fuzz/artifacts/` 不入库，转写件才是长期证据 |
| **D-41** | 计划 §13 给 Stage B 的体量预算是「新增 ~1 500 行 Java」，而 `MvpWorkload.java` 的**十 mode 主体已在 commit #1 里**（`git show HEAD:...` = 771 行）——因为 Stage A 的 POC-08/11 就已经用它做负载 | Stage B 对 Java 的实际增量只有 **+144 行 / -6**（GD-S08 峰值采样与 GD-S09 双路径加载，都是 B-2c 两项自校验红的直接产物）。体量核算按「本轮真实增量」而非「文件总行数」计，避免把 Stage A 已交的工作重复计入 Stage B 预算 |
| **D-42** | 计划 §12 指定「新开 **R-31~R-35**」五项风险，但 Stage A 已经把 R-31~R-35 用给了另外五个主题（`-l` 可观测面、并行度净损失、超大图形、宿主负载、门禁轮作废） | 不改写已发布的 R-31~R-35（它们已被 POC 报告与 ADR 引用），Stage B 的五个新风险改用 **R-36~R-40**，并在风险表变更记录里写明换号理由——编号一旦发布就是对外接口，宁可用新号也不能改动旧行的语义 |
| **D-43** | **本清单 §2 的 WP 名称与 `JPA-09-002` §8 官方包名冲突**，而且不是文案差异：首轮把 008 写成「线程 dump 解析与模型」、010 写成「数据集导入体验（CLI 端到端）」、011 写成「数据质量与可追溯性产品化」、015 写成「MVP 端到端集成」，而官方分别是 **008 基础 GC 分析 / 010 线程关系模型 / 011 死锁候选检测 / 015 MVP 报告生成**。后果已实际发生：`WP-P3-009` README 一度把「采集侧 `-l` 未接线」归给「WP-P3-008 范围」，而这个包根本不碰线程 | 按官方名重写 §2（增「本轮实际展开范围」列保住原有描述信息）+ 8 份 README 标题同步 + **风险表 R-31 的残留错引一并修正**；旧别名的工作内容逐条交代去向（见 §2 表下段）。教训：包名是规范引用品，自拟描述名等于造第二套编号 |
| **D-44** | **O4 定的交叉编译门在本机不可执行**：“R-26 只做 `cargo check` / `clippy --target x86_64-unknown-linux-gnu` 与 `-linux-musl`” 写进了口径，但本机 `rustup target list --installed` **没有任何 linux target**，`cargo check --offline -p jpa-kernel --target x86_64-unknown-linux-gnu` 实测退码 **101 / E0463 “the target may not be installed”**（离线不可 `rustup target add`），而 `scripts/quality-gate.sh` 里 **grep 不到任何 `linux` target 步骤**，归档里也从未有过这一步的输出 | 不假装做过。O4 改写为「本机只做得了的跨 target 检查（`x86_64-apple-darwin`）+ Linux 侧记为环境受限不可执行」；新增本轮真实证据 `docs/reports/evidence/POST-DOCS-VERIFY-P3B7-CROSSCHECK.txt`；**R-26 继续不宣布收窄**，并把「交叉编译通过 ≠ 运行时正确」单独立为 **R-40**（本可被 O4 掩盖的那个缺口）。P2 清单 §8 第 4 项的关闭口径同时补上这条更正 |
| **D-45** | **验收文档里的命令按原文执行不了**：`tests/fixtures/scripts/` 才是真正的脚本目录（`verify.sh` / `collect-scenarios.sh` / `collect-gc-variants.sh` / `collect-jdk21.sh`），但文档一律写成 `scripts/…`——而仓库根 `scripts/` 下只有 `quality-gate.sh` / `baseline.sh` / `verify-increment.sh` / `dev/`，照字执行就是 `No such file or directory`。这在 §16.2「构建结果/测试报告必须可复现」上是硬缺陷，不是排版问题 | 全量改写为可复制执行的路径，共 **14 处**（`scripts/verify.sh` 7 处 + `scripts/collect-*.sh` 7 处；覆盖 4 份验收 README、追溯矩阵、P0/P3 两份清单、`tests/fixtures/README.md`），改后复查两种误引均为 0 行且不产生 `tests/fixtures/tests/` 重叠前缀。`tests/fixtures/README.md` 本身混用两种路径写法（已有 12 处全路径），故也统一为全路径而不是依赖「同目录相对路径」解释 |
| **D-46** | **增量复验的汇总件从未脱敏，而自检也盖不到它**：`scripts/verify-increment.sh` 只对 `-clippy.log` / `-test.log` 调 `redact()`，但第一个 `cargo fmt` 步骤的输出是直接 `>>$SUMMARY` 的，rustup 的 `config is deprecated` 告警就把 `/Users/<用户>/.cargo/config` 原样带进了汇总件；本轮新产出的 **6 份** `POST-DOCS-VERIFY-P3*.txt`（P3B1/B23/B23F/B456/B456F/B7）全部如此，最多的那份有 **63 处** `/Users/` 命中。同时 `15-redact-scan` 的扫描范围是 `$RUN_DIR/*.log` + `$STATUS_FILE` + PoC console，**从不包括 `POST-DOCS-VERIFY-*.txt`** ⇒ 它连续多轮 PASS 与这些文件里真有泄漏同时成立，是典型的「自检存在但掩盖缺口」 | 三处都修：① `verify-increment.sh` 在 `cat` 前补 `redact "$SUMMARY"`；② 已脱敏那 6 份未入库的汇总件（脱敏后全目录 `-name 'POST-DOCS-VERIFY-*.txt'` 残留 0）；③ `quality-gate.sh` 的 `scan_archive` 把 `"$OUT_DIR"/POST-DOCS-VERIFY-*.txt` 纳入扫描，注释同步。**不追溯改写历史**：`25ce913` 里已入库的早期日志（`POST-DOCS-VERIFY-P3A-*.log` 与 20261128 四轮归档）仍含本机路径，本轮不做 history rewrite；新自检从下一轮生效。两个脚本改后均过 `bash -n` |
| **D-47** | **macOS 无绑核能力，性能类门槛只能用「披露干扰」代替「抑制干扰」**（计划 §12 点名要登记的一项，首轮定稿时漏写）。本机是 darwin，**没有 `taskset` 也没有 `sched_setaffinity`**，因此 POC-07 / POC-08 的并发与吞吐数字无法靠绑核消除同机干扰；而 P2 曾把「绑核」写进 R-28 的解除条件（`JPA-P2-首轮交付物清单.md` **§7 M2 判定** 的 (a) 臂：「≥ 20 样本、绑核、同机同参数」）——该条件在本机上**根本无法执行** | 不假装绑过核。R-28 的复测改用**隔离单臂重跑协议**（每次只跑一个臂、逐轮记录 `load1`）来取得可比较性，口径记于 POC-07 报告 §9.6（该风险已因此关闭）；POC-08 把「未绑核」直接写进 **§12 已知限制第 6 条**，并因此把 JPA-08-004 §11.3 第 10 项（资源竞争）记 **CONDITIONAL 而非 PASS**（报告 §8 结果表）；同时按 **§16 第 8 条**收口径：**规模结论不得跳机引用**，换机必须重跑。与 D-26（负载门改用 busy%）是同一个物理事实的两个侧面：无法控制调度域，就只能测量环境并把环境写进证据 |
| **D-48** | **JDK 8 臂没有可用的 JFR 通道**（计划 §12 点名的「JDK 8 无 JFR」）。实测：`jdk8.jfr` 163,598 B、文件头 `46 4c 52 00 0000 0009` ⇒ **JFR 格式 v0.9**，而 JDK 8u202 的 JFR 是**商用特性**，必须 `-XX:+UnlockCommercialFeatures`；自研解码器**显式拒读并 exit=3**，Temurin 21 的 `jfr` 工具措辞一致（`File version 0.9. Only ... 1.x and 2.x`）⇒ 这不是解析器能力缺口，而是该版本根本不在支持面内 | 按「**显式 UNSUPPORTED**」而不是「待测」登记（POC-03 §8.4 / §16，ADR-005 D6）：能力矩阵按 JDK 版本落表，JFR 2.x（JDK 21）已验、0.9（JDK 8）拒读且 UI/CLI 给出可读原因，**禁止回退成「解析出 0 事件」的静默假成功**（O7）。直接后果写进 WP 验收面：**GD-S / GD-V 的 JDK 8 臂只支撑 GC Log + Thread Dump 两条链路**，不支撑 JFR 链路（故 §4 的 DoD-1 达成只在 JDK 21 样本集上成立） |
| **D-49** | **计划 §13 的环境不变量「磁盘可用约 29 GiB」与实际不符**：定稿时 `df -g .` 实测数据卷可用 **9 GiB / 已用 96%**（同一目标早前测得 ~11 GiB，说明该数在本机是漂的）。而计划 §6 的硬约束「采集总产物 ≤ 6 GiB」字面上通过了（实测 `tests/fixtures/` = 26 MB，余量 3 个数量级），**所以真正的瓶颈不是上限而是可用空间本身**：它只剩两位数 GiB，而下一个阶段的夹具与 PoC 样本都是按百 MB–GiB 增长的 | 不把假设当事实：§1.1 新增「体积与磁盘读数」行作为该数的**唯一出处**并**同时给出可复算命令**（`du -sh tests/fixtures` / `df -g .`），以便下一轮能自己发现它变了；§4.2 第 7 项改为引用 §1.1 而不是再写一份硬编码数字；单立 **R-37**（夹具体积与磁盘预算冲突会随阶段累积，**扩充夹具前先算磁盘账**）。本偏差**不影响任何 WP 的 ACCEPTED 判定**（夹具体积未被压到不得不削减），但它是 P4 入口前的硬环境项 |
| **D-50** | **计划 §7 写的是「新增 `TaskType::Parse`」，实装用的是 `crates/task/src/core.rs:28` 已有的 `TaskType::Parsing`**。该变体从 P1 就在状态机里（`Monitoring / Collection / Attach / Profiling / Parsing / Normalization / …`），再加一个 `Parse` 会得到两个语义相同、但 `is_resumable()` / `label()` / 重试池入口都要各写一份的类型编号 | 不新增重复变体，改为复用 `Parsing` 并把「接进状态机」钉在可断言的属性上：`crates/task/tests/parse_task.rs:186` 断言 `is_resumable()`、`:195` 断言 `label() == "PARSING"`，调用方在 `application/src/service.rs:691` 与 `dto.rs:387`。**同时修文档自身的漏项**：WP-P3-002 README 原本从头到尾没提过任务类型，现在 §3 新增「任务类型」一行写明实际符号与本偏差——计划点名的符号名与代码里的名字不一致时必须登记，不能算「差不多就足」（同一口径见 D-43） |
| **D-51** | **WP-P3-009 README §4 原本把两个验收场景写成 `deadlock` / `monitor` mode——`monitor` 不是 mode 名，属事实错误**。实测口径：`MvpWorkload.java` 的分发链只有十个 `"…".equals(mode)` 分支（`:206-262`：`baseline` / `cpu` / `young-gc` / `alloc-big` / `full-gc` / `lock-contention` / `deadlock` / `pool-exhaust` / `classload` / `longrun`），**没有 `"monitor".equals(mode)`**；`monitor` 只出现在文件头注释（`:17`「GD-S06 lock-contention **monitor** 竞争 + ReentrantLock 竞争」）和线程/方法名（`workload-monitor-holder`、`monitorDeadlock`）里——把场景描述词当成了 `--mode` 取值正是错引的来源。正确对应：**GD-S06 = `lock-contention`、GD-S07 = `deadlock`**（逐个回读 `tests/fixtures/threaddump/GD-S0{6,7}*/meta.yaml` 的 `workload_mode` 字段与 `INDEX.csv` 双向校对） | 已修 README §4：写明两个 mode 实名并标注来源；同时澄清 **POC-11 的 `deadlock.txt` / `deadlock-l.txt` / `monitor.txt` / `monitor-l.txt` 住在 `poc/poc-11-analysis/fixtures/threaddump/`**，不是 `tests/fixtures/` 的 GD 样本（这两个名字里的 `monitor` 是「不带 `-l` 的对照组」而非 mode）。教训归入 PD-6 同一族：**文档里的场景名、符号名、路径必须从数据源回读，不能从语义邻近的词里挑**（同一口径见 D-43 / D-50）；本轮审计的三次命中（D-48 / D-50 / D-51）均为同一类错误 |
| **D-52** | **计划 §6 的硬要求「JDK 8 臂经 Rosetta x86_64 运行，每份报告必须声明『不代表真实 x86 硬件行为』」首轮只有 WP-P3-003 与 WP-P3-006 两份**写了该结论口径（WP-P3-009 只提了 Rosetta 背景、未给「不代表真实硬件」的结论口径），另在 `tests/fixtures/README.md` **§4.6**（行 325）与风险表 **R-38** 里有。**输入同样含 JDK 8 样本的 WP-P3-001 / 002 / 007 则完全没写**：三者的数据节各自声明了 GD-V1~V6 走同一导入 / 编排 / 归一化路径，而 `tests/fixtures/gclog/` 下的 **GD-V1-jdk8-darwin-x86_64-parallel** 与 **GD-V2-jdk8-darwin-x86_64-g1** 目录名本身就写着 `jdk8-darwin-x86_64`（目录名为实测 `ls` 所得，不是推想） | 六份 README 的 §7 各补一条（001 / 002 / 007 为适用口径，004 / 005 / 009 为不适用声明），**逐份写到自己的适用边界**而不是复制同一句话：001 = 「识别/完整性结论包含 JDK 8 输入，但不包含 x86 硬件语义，且该臂无 JFR 通道（D-48）」；002 = 「时序类观察不代表真实硬件，但状态机 / 取消 / 恢复契约与硬件无关」；007 = 「JDK 8 侧只主张『能解析且落进 `expected.yaml` 区间』，不主张 x86 部署环境的停顿基线」。001 / 002 / 007 三者均挂 **R-38**。**余下三份（004 JFR 规范化 / 005 时间线 / 009 Thread Dump）本轮 `ls` 实测输入中并无 JDK 8 样本**——`tests/fixtures/jfr/` 无 `jdk8-*` 目录、`tests/fixtures/threaddump/` 的 11 个目录全名为 `jdk21-darwin-arm64`，因此各自 §7 新增一条「**该声明在本包不适用 + 实测依据**」：把「不适用」写下来才算交代过，静默不算（同一纪律见 D-43 / D-51）。**零代码改动**：本偏差不改变任何 WP 的 ACCEPTED 判定，只补齐声明义务 |
| **D-53** | **追溯矩阵 §3.3 的校对数字不可复算，且有一处算术错**：原先写「候选 backtick token 118 → 命中 90、未命中 28」与清单 §4 / §6 的「= 11 行」，但（a）该计数没说筛选规则，换个人会得到完全不同的数（本次用全 token 口径重算得 180 / 91 / 89）；（b）§3.3 的表格是 **8 WP + Fuzz + 架构守护 = 10 个数据行**，「11」是把表头行算了进去；（c）计划 §8 点名的五个关键用例名中，`provenance_distinguishes_native_from_cross_check` **只出现在 WP-P3-003 README，漏进了追溯矩阵**（用例实存 `crates/parser-jfr/src/tests.rs:1455`，其注释即写明「计划 §8 用例」，并在 `POST-DOCS-VERIFY-P3B7-names.txt:1193` 命中） | 三处都修：① 在 §3.3 开头把规则写成可复算口径（取匹配 `^[a-z0-9_]+$` 且含下划线的 token 为候选 ⇒ **117 / 91 / 26**，含路径或 `::` 的 token 天然排除），清单 §4 / §6 只引用该口径不再各写一份（O6 / PD-2）；②「11 行」改「10 个数据行（表头另计）」；③ 把 `provenance_distinguishes_native_from_cross_check` 补进 WP-P3-003 行的单元列并标注它是 R-23 关闭前提的证据。其余四个关键用例名（`jfr_record_decoding_matches_summary_counts`、`sequence_encoding_deltas_reconstruct_arrays`、`unsupported_event_schema_is_recorded_not_dropped`、`timeline_is_monotonic_across_chunks`）已在位，本轮逐个 grep 确认 |

### 5.1 Stage B-1 完成记录：parser 四 crate 重构（计划 §5）

| 项 | 结果 | 证据 |
|---|---|---|
| 成员 | `crates/` 13 → **17**：`parser-core`(5 414 行 / 12 文件)、`parser-jfr`(3 328 / 10)、`parser-gc-log`(2 949 / 7)、`parser-thread-dump`(3 571 / 7)；`data-format` 只剩 `columnar.rs` + `builtin.rs` + `lib.rs`（1 694 / 3） | `cargo metadata --no-deps`；守护用例 `the_nine_planned_crates_are_all_present` |
| 搬迁方式 | 11 个核心模块走 `git mv`（`git status` 显示 `R`，历史保留）；三个解析器按 §6.1 展开，**块内容逐字不变**，只重排归属 + 裁剪 `use` 头 | 映射表（符号行号 → 目标文件，JFR 65 / GC_LOG 46 / THREAD_DUMP 51 条）是唯一权威记录：`scripts/dev/apply-parser-split.py` + `scripts/dev/split-module.py` |
| 行数守恒 | 旧 `data-format/src` 16 635 行 → 新五 crate 16 753 行；逐行分类：**13 123 行能在旧文件逐字定位** / 2 401 注释 / 232 `use` / 997 空行 / 129 只改可见性（D-31）/ 70 crate 骨架 / **仅 4 行是新写代码**（D-27 的 `builtin.rs`） | `scripts/dev/verify-parser-move.py` |
| 兼容门面 | 旧路径 `jpa_data_format::{jfr,gc_log,thread_dump,descriptor,…}` 全部可达；重导出名单与拆分前**逐名比对**：旧 120 项全部命中（新增 11 个模块路径 + `BuiltinParsers`）；已登记 **0.6.0 移除** | `scripts/dev/cmp-exports.py`；`data-format/src/lib.rs` 顶部注释 |
| 调用方 | `crates/data-access` 代码不需改动即可编译（唯一例外 1 行 `use` ⇒ D-27） | `cargo check --offline --workspace --all-targets` 无错无告警 |
| 架构守护 | 用例 8 → **9**；新增 `parser_crates_do_not_reach_each_other_or_the_storage_layer` 守四条禁边（`parser-core` 不认得具体解析器 / 兄弟解析器互不可见且**含 dev-dep** / 四个 parser crate 不碰 `storage`+`domain`+`data-access`+`query` / 门面必须接上四 crate）；`parser_and_analysis_crates_may_not_reach_the_entry_points` 的禁止清单补 `jpa-application`，并加「gated 集合不得为空」防止持续空转 | `crates/application/tests/architecture_guard.rs` |
| 反证有效 | 给 `parser-jfr/Cargo.toml` 临时加 `jpa-storage` 依赖 ⇒ 守护立即 **FAILED** 并指名 `["jpa-storage"]`；还原后 9 passed ⇒ 禁边真的在咬，不是 `if 存在才断言` 的装饰 | 本轮操作记录（开发闭环，不落盘） |
| 纯搬迁复验（**不进归档**） | `cargo test --offline --workspace --all-features` 退出码 0：**1 144 passed / 63 目标 / 3 ignored / 0 failed**；与 Stage A 交付态基线相比叶子名 diff **0 行**、总数相同 ⇒ 「纯搬迁无行为变化」成立（D-30） | `evidence/POST-DOCS-VERIFY-P3B1-MOVE.txt` 及其 `-test.log` / `-names*.txt` / `-leaf*.txt` |
| 最终态复验 | `fmt --check` 无差异 + `clippy --workspace --all-targets --all-features -D warnings` 退出码 0 + `test` 全绿；用例 **1 145**（+1 即新增的守护用例，叶子名差异 1 行可归因） | `evidence/POST-DOCS-VERIFY-P3B1.txt` 及其 `-clippy.log` / `-test.log` / `-names*.txt` |
| 测试目标数变化 | 55 → **63**（四个新 crate 各带 1 个 lib unittest + 1 个 Doc-test 目标），passed 计数不变 ⇒ 新增的是空目标而不是新用例 | 同两份日志 |
| 可复现工具 | `scripts/verify-increment.sh <TAG> [基线日志]`：增量 fmt/clippy/test + `src_digest` 时效 + 用例集合三段比对（全名 / 叶子名 / 总数），B-2~B-6 沿用 | 脚本头部注释；计数公式在基线日志上验证过（复现出 §1 的 1 144 / 55 / 3） |

### 5.2 Stage B-2 完成记录：负载、夹具与自校验（计划 §7）

| 项 | 结果 | 证据 |
|---|---|---|
| 负载 | `tests/fixtures/workload/MvpWorkload.java` 十 mode 全覆盖：`baseline` / `cpu` / `young-gc` / `alloc-big` / `full-gc` / `lock-contention` / `deadlock` / `pool-exhaust` / `classload` / `longrun`（`git diff` 行号 206~262 的单一 `if-else` 链）；本轮增量 **+144 / −6**（⇒ D-41） | `tests/fixtures/workload/MvpWorkload.java` |
| 夹具 | GD-S01~S10（十场景，含 JFR / GC Log / Thread Dump 三类载体）+ **额外 GD-V1~V6**（JDK 8u202 x86_64 Parallel+G1；JDK 21 arm64 Parallel+ZGC+Shenandoah+Serial）⇒ 新开一段的理由是计划 §6 只给了 GD-S，无法验收「多版本 × 多收集器」矩阵（⇒ **D-36**） | `tests/fixtures/INDEX.csv`（**52 行**）、`tests/fixtures/scripts/collect-gc-variants.sh` |
| 采集链 | `tests/fixtures/scripts/collect-scenarios.sh` 修六类根因（含反引号 lint 守护）；长窗口一律 `settings=continuous` 以避开入库体积门（⇒ **D-25**） | `tests/fixtures/scripts/collect-scenarios.sh`；`tests/fixtures/README.md` §4.4 |
| 自校验 | 定稿时实跑：`bash tests/fixtures/scripts/verify.sh --index` → **170 条断言全过**；`bash tests/fixtures/scripts/verify.sh`（全量）→ **338 条断言 / 退码 0** | 两条命令的尾行输出（§1.1「夹具与自校验」行） |
| 修掉的假口径 | ① GD-S02 热点栈帧计数与 GD-S09 `ClassLoad=63` 两项自校验红的真因是**计数锚定写法**，不是样本；② `jcmd/jstack` 与 `jcmd Thread.print -l` 的 `Locked ownable synchronizers` 实测由 **`-l`** 决定而不是由命令决定（⇒ **D-33**）；③ GD-V `meta.yaml` 缺 `file:` / `expected:` 导致全量模式 6 项红而 `--index` 模式全绿（⇒ D-36）；④ 负载 pool 峰值的统计定义在 README 与 `expected.yaml` 两处不同源 | `docs/reports/acceptance/WP-P3-001/README.md` §4；`tests/fixtures/README.md` §4.5/§4.6 |

### 5.3 Stage B-3/B-4/B-5 完成记录：八个 WP 实装（计划 §5、§8、§9）

每个 WP 的完整八节证据在 `docs/reports/acceptance/WP-P3-0nn/README.md`，本表只登记「落在哪个目标 + 关键机制」：

| WP | 官方名称 | 直接目标（定稿轮实测 passed） | 关键机制 / 必须记住的取舍 |
|---|---|---|---|
| 001 | 文件识别与导入 | `jpa_application` `tests/import_service.rs` **21** + `tests/import_e2e.rs` **9** | 识别只信内容头不信扩展名；完整性校验（sha256/size）后登记；Dataset 版本递增；被拒文件不留登记行（五类负例逐条断言） |
| 002 | 解析任务编排 | `jpa_task` lib **67** + `tests/parse_task.rs` **11** + `app-cli/tests/data_commands.rs` **13** | 单写者、预算前置、取消语义；任务类型复用既有 `TaskType::Parsing`（⇒ **D-50**，不新增重复变体）；CLI `data` 命令组（import/inspect）；**退出码单源化** `InspectReport::exit_code()`（⇒ D-34：原先 `inspect` 用 6、`import` 用 11 表达同一判据） |
| 003 | JFR Parser | `jpa_parser_jfr` lib **172** + `tests/fuzz_regressions.rs` **3** + `jpa_data_format/tests/fixtures_real.rs` **9** + `tests/facade.rs` **3** | 自研 chunk/常量池/record 解码上为主路径，外部 `jfr` 工具降为交叉校验与门控兜底（⇒ **D-35**：受影响断言按新契约重写，`native/synth.rs` 只为造出真实夹具里没有的四个形态）；严格/恢复两条视图都有独立断言 |
| 004 | JFR 元数据与事件规范化 | `tests/jfr_normalization.rs` **9** + `jpa_data_access` lib **19** + `tests/entity_store.rs` **14** | 计划 §8 八类逐类有归属：GC/线程/锁/类加载/Safepoint/JIT → `UnifiedEvent`+`EventCategory`，CPU 采样与分配 → `Sample`+`SampleType`；分类表是代码里的常量清单（`planned_categories`）而不是口头约定；不支持事件进 `Unsupported` 不静默丢弃（O7） |
| 005 | JFR 时间线 | `jpa_query` lib **41** + `tests/timeline.rs` **6**（另有 `tests/limits.rs` 17、`tests/cross_source.rs` 16） | 排序/过滤/分组/时间范围查询 + **跨 chunk 时间单调** + 边界 1 ms 舍入容差显式记账（`window_edge_rounding`）；多 chunk 证据源是**两份真实录制的字节拼接**，非生成器 |
| 006 | GC Log Parser | `jpa_parser_gc_log` lib **28** | JDK 8 Legacy / JDK 9+ Unified 分类不互串；`UnparsedLine` 必须记账——GD-V2 的 3,309 行未解析是 JDK 8 G1 region 明细行，属**已知且被记账**而非失控 |
| 007 | GC 事件规范化 | `tests/gc_log_normalization.rs` **14** | 周期 / Pause / Heap / Collector 归一化并与 `expected.yaml` **对账到数字**；本文的「归一化」与官方包名的「规范化」同义，crate/test 名不改以免双口径 |
| 009 | Thread Dump Parser | `tests/lock_evidence.rs` **15** + `tests/fuzz_regressions.rs` **4** + `jpa_parser_thread_dump` lib **25** | 锁信息补全到可重建环的粒度；**单次 dump 只输出死锁候选**（O7 硬约束），死锁声明位是快照级而不是线程级；ownable 依赖 `-l`（⇒ D-33，采集侧接线属下一轮） |

阶段层交付：`data-format` 门面补新符号再导出且由 `tests/facade.rs` 守住；`architecture_guard` 用例 8 → **9** 且覆盖 `native` 子模块的四条禁边；R-29 时间敏感断言第五例已在 `crates/task` 修掉（⇒ **D-37**）。

### 5.4 Stage B-6 完成记录：fuzz 基线与门禁接入（计划 §10）

| 项 | 结果 | 证据 |
|---|---|---|
| 目标与语料 | 三目标 `parse_jfr` / `parse_gc_log` / `parse_thread_dump`；每目标 **18 条种子**（共 54 条），均 `head -c 65536` 有界切片（libFuzzer 会直接丢弃超 `-max_len` 的种子，不切片等于 0 条 ⇒ **D-39**）；去重守卫因此抓到 **2 条假种子**并改为按行改写的构造样本 | `fuzz/corpus/*/`（实测各 18 个文件）、`fuzz/corpus/README.txt`（逐条来源与变换） |
| 崩溃处置 | 合计 **9 处**（7 溢出/越界 + 2 造假），首轮 3 个 panic → 修 5 处 → 反证再暴露 4 处 → 修复后复跑再报 2 处 ⇒ 全部转写为 **14 条回归用例**：`parser-core/tests/fuzz_regressions.rs` 5、`parser-jfr/tests/fuzz_regressions.rs` 3、`parser-thread-dump/tests/fuzz_regressions.rs` 4、`parser-gc-log/src/tests.rs` 2（⇒ **D-40**） | 四文件用例名已进追溯矩阵 §3.3；`docs/reports/fuzz/P3-Fuzz-基线.md` §4/§5 |
| 时长门槛 | 首轮用 `-duration=130` **根本没生效**（该 flag 在此 libFuzzer 构建里不存在，libFuzzer 对不认识的 flag 只告警不报错），三目标实际只跑 58 / 2 / 5 s 就因崩溃退出（⇒ **D-38**）；改用 `-help=1` 实测存在的 `-max_total_time` 后复跑：各 **132 s**，exec **972 / 2,661 / 19,519**，**零新崩溃** | `docs/reports/fuzz/P3-Fuzz-复跑证据.txt`；`P3-Fuzz-基线.md` §3.1/§6 |
| 门禁接入 | `quality-gate.sh` 新增 `20-fuzz-smoke`，默认 **SKIPPED 留痕**（需 `--fuzz`，因它依赖 nightly 且会写 `fuzz/artifacts/`）；已隔离实跑验证该步骤本身可用，并加两道自检：日志出现 `unrecognized flag` 直接判红、实测秒数 < 要求秒数且非崩溃退出也判红 | `scripts/quality-gate.sh` 的 `run_fuzz_smoke()`；Stage B 门禁轮 `summary.txt` 的 `20-fuzz-smoke=SKIPPED(需 --fuzz)` |
| 不入库部分 | `fuzz/artifacts/` 与 `fuzz/target/` 不入库（可重建且含崩溃现场）；**转写件才是长期证据** | `.gitignore` + `docs/reports/fuzz/` 两份转写件 |

## 6. 证据索引

- PoC 报告：`poc/reports/POC-03-实验报告.md`、`POC-08-实验报告.md`、`POC-11-实验报告.md`、`POC-15-实验报告.md`（各按 §22.1 十六节）
- 原始数据：`poc/reports/data/POC-03-*`、`POC-08-*`、`POC-11-*`、`POC-15-*`（console 与 JSON 同源，路径已脱敏）
- 决策：`docs/adr/JPA-ADR-005-JFR解析策略.md`、`docs/adr/JPA-ADR-006-egui渲染策略.md`
- 被测代码：`poc/poc-03-jfr/`、`poc/poc-08-scale/`、`poc/poc-11-analysis/`（含 `java/` 采集脚本与 `fixtures/` 真实样本）、`poc/poc-15-egui/`
- 门禁：`scripts/quality-gate.sh`（步骤 16~19 + 负载门 + 证据时效自检）、Stage A 归档轮目录（**轮号见 §1，唯一权威**）
- P2 侧收口：`docs/reports/JPA-P2-首轮交付物清单.md` §10、`docs/reports/JPA-P0-技术风险登记表.md`（R-26/28/30 更新 + R-31~R-35 新增）

**Stage B 侧**（本轮新增）：

- 验收证据：`docs/reports/acceptance/WP-P3-001,002,003,004,005,006,007,009/README.md` 共 **8 份**，严格 `JPA-09-002` §16.2 八节；标题已按 §8 官方包名对齐（⇒ D-43）
- 唯一 Stage B 门禁轮：`docs/reports/evidence/20261201T095850Z/`（`--offline --no-poc`，10 PASS + 9 项按设计 SKIPPED，`结论=PASS` / `证据时效=FRESH`）
- 增量复验链（均非 DoD 证据，只证明文档编辑未动代码）：`POST-DOCS-VERIFY-P3B1-MOVE.txt`（纯搬迁 1 144）、`POST-DOCS-VERIFY-P3B1.txt`（1 145 / 63 目标）、`POST-DOCS-VERIFY-P3B23F.txt`（B-2/B-3 后）、`POST-DOCS-VERIFY-P3B456.txt` 与 `POST-DOCS-VERIFY-P3B456F.txt`（B-4/B-5/B-6 后，1 403 / 74 目标，EQUIVALENT）、`POST-DOCS-VERIFY-P3B7.txt`（定稿后终验）及各自的 `-test.log` / `-clippy.log` / `-names*.txt` / `-leaf*.txt`
- 跨 target 核查：`docs/reports/evidence/POST-DOCS-VERIFY-P3B7-CROSSCHECK.txt`（D-44 / R-40 的唯一证据源；三段实测 + 四条结论，已剔除本机用户目录与镜像站路径）
- fuzz：`docs/reports/fuzz/P3-Fuzz-基线.md`（目标/语料/门槛/9 处处置/首轮口径更正）、`docs/reports/fuzz/P3-Fuzz-复跑证据.txt`（三目标各 132 s 实跑与 exec 数）；回归用例在 `crates/parser-{core,jfr,thread-dump}/tests/fuzz_regressions.rs` 与 `crates/parser-gc-log/src/tests.rs`
- 夹具：`tests/fixtures/INDEX.csv`（52 行）与 `tests/fixtures/README.md` §4.4 / §4.5 / §4.6；采集与自校验脚本 `tests/fixtures/scripts/{collect-scenarios.sh,collect-gc-variants.sh,verify.sh}`
- 追溯：`docs/reports/JPA-P0-003-追溯矩阵.md` **§3.3「P3 已回填行」**（计划 §12 写的是「迁入 §3.2」，但那里已被 P2 回填行占用，故按现有编号新开 §3.3——内容口径不变）：8 WP + Fuzz 基线 + 架构守护 = **10 个数据行**（表头另计，首轮写成的「11 行」把表头算进去了 ⇒ **D-53**），引用的 **91 个用例名**已**逐个校对两轮**：`POST-DOCS-VERIFY-P3B456F-test.log` 与更强的终验轮 `POST-DOCS-VERIFY-P3B7-names.txt`，两轮均 **91/91** 命中；候选 / 命中 / 非命中的筛选规则写在该节开头（117 / 91 / 26），不再靠手点）
- 台账：`docs/reports/JPA-P1-工作包台账.csv` **28 → 36 行**（14 字段集合恒定；8 行 P3 的 Planned 窗口记 `P3-B3/B4/B5`，Blockers 列写各包真实用例名与数字）
- 风险：`docs/reports/JPA-P0-技术风险登记表.md` 新增 **R-36~R-40**（编号避开 Stage A 已发布的 R-31~R-35 ⇒ D-42）并修正 R-31 残留错引（⇒ D-43）；**定稿后审计（⇒ PD-7）**另改三处描述：R-37 的磁盘数改为引用 §1.1、R-38 加 JDK 8 JFR 不适用的限定（⇒ D-48）、变更记录新增一行「只改描述不改判定」
- 计数口径：本文件 **§1.2**（计划 §11 要求的固定四式 + `ignored = 3` 的逐项构成，已实跑复核）
- 工具：`scripts/verify-increment.sh`（增量复验，以内容哈希而非 mtime 判定时效）、`scripts/quality-gate.sh`（`20-fuzz-smoke` 步骤 + 两道自检）

## 7. 定稿纪律偏差（相对 P2 清单 §9.2 的冻结规则）

本节只记**流程层**的偏差（§5 记的是技术层）。每条都给出为什么要改、以及改动后
靠什么机制仍然可审：

| ID | 偏差 | 理由与约束 |
|---|---|---|
| **PD-1** | 一个 Stage 一个 commit（计划 §0「提交授权」），P2 是「全程不提交、最后一次性写」 | 根治 R-30：P2 的单轮未提交变更数一路增长到数百项，使「证据对应哪份代码」只能靠 mtime 推断。本轮在「唯一门禁轮已归档 + 文档已定稿」之后才落 commit，**提交前告知文件范围** |
| **PD-2** | 易变数（HEAD / 未提交变更数 / 测试总量 / 轮号）的唯一权威从 P2 清单 §1 换到**本文件 §1**，其余位置只引用「§1 + 轮号 + 日志文件名」 | 同一数字出现在三处就会有两处过时（P2 实际发生过）；纯文档编辑不使已发布数字作废 |
| **PD-3** | 判定证据是否覆盖当前代码，以 `src_digest`（内容哈希）优先于 mtime | 门禁轮运行期间禁止改 `crates/*/src/*.rs` 与 `poc/*/src/*.rs`（否则 `EVIDENCE_STALE`）；正在被 bash 执行的脚本本体同样不得改 |
| **PD-4** | 门禁不过可以带 `PASS_WITH_LIMITATIONS` 交轮（计划 §4，依 `JPA-09-005` §2.1），但**不得为凑 PASS 反复重测** | 本轮真实代价：四轮 ABORTED 各自有可归因的缺陷（D-20/D-23/D-24/D-26），均为**缺陷修复**而非重测撞绿；每一轮的作废理由写在该轮目录或本文件 §1 |
| **PD-5** | 新增退出码 `4 = DEFERRED`（环境不达标），既不计绿也不计红 | 把「环境门槛不可达」与「被测代码回归」分开，否则性能门槛会退化成可被环境噪声掩盖的噪声信号（O8） |
| **PD-6** | 定稿阶段的文档批量改写是**整份重写**，会把未改内容的文件 mtime 也推前 | 本轮实例：13 个文件的 mtime 晚于 Stage B 门禁轮归档，其中 2 个在 `crates/` 下（`parser-gc-log/src/tests.rs`、`parser-thread-dump/tests/fuzz_regressions.rs`）——若按 mtime 判定会误报 `EVIDENCE_STALE`；而定稿时复算 `src_digest` 仍为 `8e3ee276ae9ac62f`（⇒ §1.1），证明 PD-3 的「内容哈希优先」不是口号。**同时记下一个真缺口**：`src_digest` 只覆盖 `*/src/*.rs`，`tests/` 下的改动它看不出来，那条只能由「用例名集合 EQUIVALENT」守住——定稿后终验 `P3B7` 就是为此而跑，而不是走过场 |
| **PD-7** | **定稿不等于完成：commit #2 落盘后又做了一次逐条回到计划原文的审计，并因此多落 docs-only 提交** | 审计发现四项**登记缺失**（计划 §12 点名但首轮定稿时没写的 D-47 无绑核 / D-48 JDK 8 无 JFR 通道 / D-49 磁盘假设不符 / D-50 计划写的 `TaskType::Parse` 实为复用 `Parsing`）与两项**口径缺失**（计划 §11 要求「四式写进清单 §1」而首轮只引用计划；计划 §13 的风险敞口分支无人交代是否走过），已全部落盘：新增 §1.2 / §4.3 与 §1.1 体积行，§5 新增四行偏差，WP-P3-002 README §3 补任务类型行。重要口径：**本次审计不改变任何判定**（八包仍 ACCEPTED、0.5.0 仍 PASS_WITH_LIMITATIONS、四式数字仍 1 403 / 74 / 3 / 0，`src_digest` 仍 `8e3ee276ae9ac62f`）——补的是证据链完整性，不是结论。**提交策略在此收线**：审计后的 docs-only 提交**不再逐处回填自己的哈希**（PD-2 的自指限制无限次成立），改用 `git log --oneline` 自查；文档不靠写死自身哈希来证明可追溯。**审计第二轮（本行追写）**：又抖出三项——**D-51**（WP-P3-009 README 把 GD-S06 的场景写成 `monitor` mode，而 `MvpWorkload` 无该 mode）、§16.3「Mock 数据不得充当验收依据」在 WP-P3-005 / 007 / 009 三份 README 里只写在结论节而未写进数据节（补后每份均能指到具体行号与真实夹具路径）、以及 **PD-8** 的新实例。审计结论仍不变：八包 ACCEPTED / 0.5.0 PASS_WITH_LIMITATIONS / 四式 1 403–74–3–0 / `src_digest` 仍 `8e3ee276ae9ac62f`（**零代码改动**）。**审计第三轮（再追写）**：又抖出 **D-52**（计划 §6 的「每份报告必须声明不代表真实 x86 硬件行为」首轮只有 003 / 006 两份，现六份逐份交代：001 / 002 / 007 写适用口径、004 / 005 / 009 写「不适用 + `ls` 实测依据」）与 **D-53**（追溯矩阵 §3.3 的用例名计数不可复算、「11 行」把表头算进去、计划 §8 点名的 `provenance_distinguishes_native_from_cross_check` 漏进矩阵）。判定仍不变（⇒ PD-8 本轮又两次命中：终端 phantom 空格导致的匹配失败与两处中文错字） |
| **PD-8** | **从终端输出里复制中文文本当作精确匹配串不可靠**：终端在 CJK 换行处会插入 phantom 空格，导致编辑工具连续两次匹配失败（本轮实例：WP-P3-007 §4 的「170 条断言全绿。」在终端里被显示成「全绿 。」，而文件内并无该空格） | 写精确匹配串前先用文件读取工具拿原文，或用 `python3` 打 `repr()` / `str.count()` 确认锚点存在且唯一（本轮即用 `count()` 发现两个候选锚点各只出现 1 次）；**错字修正类编辑必须逐字重打 new_text**，否则会把错字一起抄进替换串；同一口径适用于校验脚本——表格列数校验要先归一化转义竖线 `\|`，否则会把正文里的 `\|` 当成列分隔而误报 |
