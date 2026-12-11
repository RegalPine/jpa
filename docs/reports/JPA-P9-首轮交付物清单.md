# JPA-P9 首轮交付物清单

P9 = Agent 与产品化交付（M9 / 版本 **2.0.0**）。本清单是「P9 对外交付了什么、以什么口径、哪里没做」的**唯一落盘处**；易变数（crate 计数、测试四式、digest、步数构成）只在本节存权威值，其余文档只引不存。结构逐节沿用 `JPA-P8-首轮交付物清单`（§0~§8），判定纪律同为 evidence-grade——每个数字实测、每个偏差登记、每道门 rc 有出处。与 P8 的头条差别是：P8 的负面判定是算法门槛 A1 判红，而 **P9 的头条判定是「产品交付面成立、发布信任面不成立」**——`.app`/`.dmg`/离线包/迁移三臂都实测通过，但没有 Developer ID 签名与公证、Windows/Linux 只有干跑臂（⇒ §4.1），本清单不为此调整口径。

## 0. 已裁定口径（详见入口文档 §2 / §3）

| # | 裁定 | 一句话 |
|---|---|---|
| **O1** | 单轮全量 | 一次 Stage 0~9 走完 13 个 WP；台账收口、M9 判定、POC-16 双阶段各只做一次 |
| **O2** | 版本 bump + 同轮翻导航 | `[workspace.package] version` **0.5.0 → 2.0.0**（单跳，无已发布中间版，**D-309**），nav 翻转同轮完成 ⇒ D-91/R-55 的解锁条件在本轮同时满足 |
| **O3** | 不做自然语言意图入口 | WP-P9-001/002 只做上下文与计划对象模型 + 结构化请求的能力选择；`LanguageModel` 接口不做，`JPA-00-005 §8.6` 第 1 条判**不满足**并登记（**D-314**）；守护用例 `no_natural_language_entry_point_exists` 钉住 |
| **O4** | Desktop 12 页全量翻转 | nav 按 06-001 §6.1 名单重写（含 Agent 页），全部页面数据来自既有 service 真出口，零假数据 |
| **O5** | POC-16 双阶段 CONDITIONAL | Stage 0 原型臂（`poc/poc-16-cli-skill`，零 `jpa-*` 依赖）判 PASS(CONDITIONAL)；Stage 9 用正式 agent-skill/agent-core 复测**同一冻结 manifest 集**，冻结集落盘后不得回改 |
| **O6** | Agent 不升格 | 诊断类 Skill 继承 P8 六态词表、证据缺口封顶与 A1 未达的限制披露，原样透传 |
| **O7** | 零新增依赖白名单 | 全轮只允许两个新依赖：`serde_yaml_ng 0.10.0`（+unsafe-libyaml 0.2.11）、`pdf-writer 0.15.0`（零依赖）；POC-16 原型臂连这两个也不用 |
| **O8** | 存储复用优先 | `investigation_*` 不建第二套，复用 P8 七表；只新建 **6 张**（`skill_definition`/`skill_version`/`capability_definition`/`capability_execution`/`skill_execution`/`deployment_unit`） |
| **O9** | 审批永不自执行 | L3/L4 只产出**审批请求对象**（八项信息，06-003 §9.3），执行回 `diagnostics` 八要素闸门；A0~A4 由平台侧闸门判定，Agent 不得自升等级 |
| **O10** | SecurityGate 单一入口 | 权限/预算/审批/审计全走既有 `security::policy/approval` + `audit`；`ExecutionContext` 只能由可信侧构造 |
| **C1~C10** | 规范冲突裁定十条 | 逐条住入口文档 §3；后果件是 **`JPA-ADR-010`**（Agent 确定性规划与 Skill 双格式同源，九要素）与 D-305~D-314 / **D-316** |

## 1. 交付基线（易变数唯一权威）

| 项 | 值 | 证据 |
|---|---|---|
| **唯一权威门禁轮** | `docs/reports/evidence/20261208T083843Z/`：`bash scripts/quality-gate.sh --offline --fuzz --baseline`，**43 步 = 34 PASS + 9 PASS(CONDITIONAL) + 0 FAIL + 0 SKIPPED**。PD-96 四判据逐字复算：步数行 `^[0-9]{2}[a-z]?-[a-z0-9-]+=` → **43**；`=(FAIL\|SKIPPED\|DEFERRED\|ERROR)` → **0**；收尾三行齐（`证据时效=FRESH`、`结论=PASS`、`src_digest=edf20faad9142fb1`）；`index.md` 在。时效两行 `latest_code_mtime=1796718217` < `archive_started=1796719123`（与 P8 同形：mtime 粗筛 + 内容哈希定性） | 该轮 `summary.txt` + `index.md` + 43 份逐 step log |
| **九条 CONDITIONAL 的名单** | `16-poc-03`、`21-poc-05`、`21b-poc-05-selftest`、`22-poc-10`、`22b-poc-10-selftest`、`25-poc-12`、`27-poc-13`、`30-live-smoke`、`32-diagnosis-eval`——**全部是历轮继承的 PoC 条件臂**，本轮新增的 `33-poc-16` / `33b-poc-16-selftest` / `34-release-smoke` 三步均判纯 **PASS**（计划 §Stage 9 的「新增步不得靠 CONDITIONAL 过关」） | 同轮 `summary.txt` 的 `=PASS(CONDITIONAL)$` 九行 |
| **被弃轮（逐条给因，不得静默丢弃）** | `ABORTED-20261208T075115Z`（首个 43 步轮，**01-fmt + 04-test 两步就红**，跑到 12-poc-07 人为终止；根因 **D-349** 的 `targets.len()==8` 与 11 处 fmt）· `ABORTED-20261208T081125Z`（**41 步且无收尾行**，**D-352** 的 `trap … RETURN` 泄漏宕在 34 步之后，缺 `15`/`20` 两行）· `20261207T085349Z`（Stage 0 的 **40 步轮**，本身 PASS 但步数与判据集都是 Stage 0 的，只作 Stage 0 出口自证、**不作 M9 权威**——**D-353** 报的 22 格伪不符正是误拿了它当基准） | 各目录 `summary.txt` 行数与收尾行有无（两个 `ABORTED-*` 天然不进段八的 `20*` glob） |
| 门禁轮 Git 状态 | HEAD = **`f278bc854935bf64987e3894987b126226c34cee`**（main，P8 收口 commit）；起轮时刻 `summary.txt` 自述 **163 个未提交变更**，本清单定稿时复测 `git status --porcelain` = **186 行**（构成 38 `??` / 118 `M` / 11 `D` + **19 `D `**；前三段 167 行是定稿态，**19 行 `D `（暂存态删除）是定稿之后一次跟踪面清理新增的**——19 件 `.class` 编译产出 `git rm --cached` 剔除、盘上件保留，见 §5.1 第 12 条；差额是收口文档与判据件本身，其中末两轮加的 4 行是 §22.6 第 8/9 项、§22.7/§22.8 与 D-357/D-358 的改文，零 `.rs` 变更）；全部随收尾 commit 落盘（**PD-87** 裁定：单轮全量、以权威轮为准，不做阶段 commit） | 同轮 `summary.txt`「Git 提交 / Git 分支 / 工作树状态」三行 |
| 工具链 | rustc **1.99.1** (58cf8f9c3 2026-10-13) / cargo **1.99.1** (5f94df478 2026-08-27) / clippy **0.1.99**，全程 `--offline`（无网络拉包，依赖面与 P8 同） | 同轮 `summary.txt` 头部 |
| **主机口径（两件事，不得混用）** | 门禁自述 **`Darwin 25.6.0 arm64`**（`uname -r`）；产品版本 `sw_vers -productVersion` = **`26.7.3`**；基线臂另记 **8 核 / 16 GiB** | 同轮「主机」行 vs `sw_vers` vs `13-baseline.log` 环境行 |
| **测试总量（交付态）** | 主 workspace **4 140 passed / 177 个测试目标 / 9 ignored / 0 failed**（P8 是 3 799 / 149 / 9 / 0 ⇒ **+341 例 / +28 目标**）；poc workspace **608 passed / 55 个测试目标 / 5 ignored / 0 failed**（P8 是 560 / 52 / 5 / 0 ⇒ **+48 例 / +3 目标**） | 同轮 `04-test.log` / `08-poc-test.log` 按 §1.2 四式 + 逐包求和互校 |
| **逐 crate 归集（P9 增量）** | 三个新 crate 的 lib：`jpa_agent_core` **78**（context 10 + planner 15 + tools 18 + guard 22 + evidence 11 + lib 2）、`jpa_agent_skill` **62**（manifest 8 / registry 7 / loader 7 / validator 11 / invocation 13 / exporter 10 / shipped 4 / lib 2）、`jpa_report` **23**（自 `application` 拆出，C10）；既有 lib 变动：`jpa_domain` 317 → **332**（`agent.rs` +15）、`jpa_application` 133 → **114**（−19 = report 模块迁出，非用例减少）、`jpa_contracts` 3 → **17**（`tool.rs` 八例 + 契约面）、`jpa_data_access` 59 → **62**、`jpa_storage` 202 → **204**、`jpa_app_desktop`(lib) 19 → **28**、`jpa_visualization` **89** 与 `jpa_collector_core` **85** 本轮不变；集成目标新开：`entry_surface` 7、`skills_e2e` 12、`frozen_reconciliation` 12、`shipped_matches_the_on_disk_tree` 7、`skill_docs_restate_the_nine_prohibitions` 6、`skill_batch` 11、`version_surface` 6、`poc16_formal_arm`（app-cli **5** / app-desktop **4**）、`recovery_seven_items` 4、`upgrade_drill` 8、`gc_stw_caliber` 3、`export_parity` 7 与 report 侧九个渲染域目标（anomaly 4 + diagnosis 6 + diagnostics 3 + gc 3 + lock 3 + monitoring 3 + thread 4 + trace 5 = **31**，加 `export_parity` 恰为 `crates/report/tests` 的 **38**）；既有目标增量：`architecture_guard` 15 → **19**、`entity_store` 42 → **46**、`enum_cardinality` 45 → **47**（住 `crates/domain/tests/`，非 data-access）、`migration` 6 → **7**、`fuzz_seeds` **5 → 5 + 7**（第 9 目标两段）、`offscreen` 12 → **25** | 同轮 `04-test.log` 按 `(?:Running\|Doc-tests) … deps/<name>-<hash>` 归集；`.scratch/probe-claim/pkg-attr.py` 解出 **177 段 / 求和 4 140** 与四式互校 |
| **ignored 9 的构成（与 P8 同构成、无新增）** | 六条 test 级：`detection_operations_are_measured_and_linearity_is_guarded`、`root_cause_operations_are_measured_and_linearity_is_guarded`、`a_key_budget_caps_the_peak_and_says_so`、`the_peak_follows_key_cardinality_and_not_the_sample_count`、`cli_end_to_end_latency_matches_the_recorded_baseline`、`kernel_type_operations_are_measured_and_written_to_csv`；三条 doc-test：`probe::lifecycle`、`probe::selector`、`procres::CountingGlobalAllocator` ⇒ 前两条是开销基准本体（由 `13-baseline` 以 `--ignored` 实跑），**不是藏用例** | `grep -E '^test [^ ]+ \.\.\. ignored' 04-test.log` |
| workspace 成员 | **40 个 crate**（P8 的 37 + `agent-core` / `agent-skill` / `report`）；`Cargo.lock` 全部 `jpa-*` 包 **`2.0.0`**（无半 bump，由 `architecture_guard` 的一致断言 + 变异证明把守）。计划 §4 写的 **39** 是 C10 拆分前的预估，实测 **40**（⇒ **D-338**） | `ls -d crates/*/ \| wc -l`；同轮「主 workspace」行；`Cargo.toml:13` |
| **模型与存储接线增量（逐条对账计划 §4 十行断言）** | ① crate 37 → **40** ✓；② `DOMAIN_TABLES` 59 → **65**、`ALL_TABLES` 70 → **76**（**七处** pinned 断言改前跨 src+tests 全集 grep 后同改）✓；③ `SUPPORTED_SCHEMA_VERSION` 2 → **3** 且 `apply_v3` 存在、v1/v2 跨级臂实测 ✓；④ `EntityMapping` 38 → **44**（每新表 1 条，guard 同步 `>= 44`，实测恰 **44**）✓；⑤ `enum_cardinality` 登记基数 45 → **47**（+`wp_p9_agent_five_enums_are_locked`、+`wp_p9_plan_status_edge_set_is_the_s22_2_diagram`）✓；⑥ fuzz 目标 8 → **9** ✓；⑦ 门禁步 40 → **43** ✓；⑧ 台账 96 → **109 数据行**（WP-P9 十三行 `:98~110` 全 ACCEPTED，上限 CONDITIONAL）✓，**当前树 123 数据行 / 124 行**（2026-12-08 补账轮 +14，见 §5.1 第 13 条）；⑨ version 0.5.0 → **2.0.0** ✓；⑩ Desktop nav 3 → **12 页全 Live** ✓。**十个全中，无需回改计划** | 上表各行命令；`scripts/dev/p9-exit-gate.sh` 段一~段四 |
| poc 成员 | **18 个目录 / `members` 数组 17 条**（`poc-18-cross-platform` 直跑不进 members，两口径同时写，**PD-86**）；本轮新增 **`poc-16-cli-skill`** 已入 `members`，故 `06/07/08` 三臂覆盖它 | `grep -n 'members' -A 18 poc/Cargo.toml`；同轮「poc 成员」行 |
| **体积（可复算，双口径）** | ① tracked diff `git diff --numstat -M HEAD -- crates fuzz tests poc` = **122 个文件 / +7 502 / −9 116**（文件数由 111 → 122 的 +11 件是 §5.1 第 12 条那次清理在 `poc` 侧退跟踪的 `.class`，字节码在 numstat 记 `-` 故**两侧行数一字未变**；删除几乎全是 `crates/application/src/report/*.rs` 迁出：cpu 950 + anomaly 598 + diagnosis 557 + trace 468 + thread 461 + monitoring 399 …；新文件未跟踪故 `-M` 配不上 rename，**不得把 −9 116 读成「删了九千行代码」**）；② 未跟踪件 `git ls-files --others --exclude-standard` = **589 个文件**，其中 `.rs` **78 个 / 39 670 行**（`*/src/*.rs` 54 个 **32 374** 行、`*/tests/*.rs` 22 个 **6 696** 行、余 2 个 600 行），非 `.rs` **511 个 / 67 383 行**（`docs/` 391 个多为门禁归档与 raw 基线、`fuzz/` 24 个是语料、`poc/` 41 个含 GD-P30 夹具） | ①② 式命令 + `git status --porcelain` = **186 行** |
| **体积口径的第二与第三条（防顶替）** | ① 的 **122 文件 / +7 502 / −9 116** 只在**带路径限定**（`-- crates fuzz tests poc`）时成立，其中**两侧行数 +7 502 / −9 116 定稿复算一字未变**——Stage 9 收口改的全部是 `docs/` 与 `scripts/dev/`，不碰代码面，这正是行数不变的成因而非巧合；而文件数 111 → **122** 的唯一成因是定稿后 §5.1 第 12 条那次 `.class` 退跟踪（11 件住 `poc` 侧）。② 不加路径限定的全仓口径 `git diff --numstat -M HEAD` = **148 文件 / +8 338 / −9 191**。与 ① 的差额 **26 文件 / +836 / −75 行**已逐文件实取并对账：`docs/` + `scripts/` 侧 **23 文件 / +650 / −36**（ADR-009、追溯矩阵、风险登记表、台账 CSV、六份 `baseline/*.csv`、`evidence/index.md`、`md-table-check.py`、`p8-decomposition-audit.py`、`p8-exit-gate.sh`、`quality-gate.sh`，另 **8** 件是清理新增的 `docs/reports/evidence/**/classes-*/*.class` 删除行——字节码不加行）+ 仓根 **3 文件 / +186 / −39**（`.gitignore` **17**/0、`Cargo.lock` 135/38、`Cargo.toml` 34/1），两侧行数与文件数均**精确可加**（122+23+3 = 148、7 502+650+186 = 8 338、9 116+36+39 = 9 191）。**两个口径不得互相顶替**；而本清单自身与四份 P9 交付件均为 untracked，**不在这 148 行里**（同 §5.1 第 1 条的口径差形状） | 三条式命令逐字对跑 + 逐文件名单 `comm -23`；可加性另测 `git diff --numstat -M HEAD -- .gitignore Cargo.lock Cargo.toml`；清理后重取差额名单实测其中 `.class` **8** 件、`git ls-files '*.class'` = **0**、`git check-ignore -v` 三族路径均命中 `.gitignore:71` |
| **fuzz 基线** | **九目标**各实跑 ≥120 s 全 `rc=0` / `deadly=0` / `unrecognized=0`，合计 **1 686 673** runs（逐目标读数与三条口径住入口文档 **§22.1/§22.2**；会话 `fuzz/sessions/20261208T071010Z-p9-fleet/`）；权威轮内 `20-fuzz-smoke` 再把 199 条入库种子喂九目标各 30 s ⇒ **新增崩溃 0**；语料 **199 条 / 2 443 951 B**（含根 `README.txt` 则 200 / 2 481 307 B，双口径已互校）；第 9 目标 `tool_call_input` 的 **PD-94** 注入反证真跑失败分支出 artifact 且现场已清 | `docs/reports/evidence/20261208T083843Z/20-fuzz-smoke.log` 尾行 + 入口文档 §22.1 表 |
| **性能基线** | 本轮 `13-baseline`（raw 批次 `docs/reports/baseline/raw/20261208T085437Z`）：build `hot-noop` **0 s** / `hot-touched-kernel` **83 s**；CLI 中位 `perf:version` **7 ms**（门槛 20，首样本 796 ms 冷启动如实保留）、`perf:doctor` **4 ms**、`perf:task-submit-demo` **36 ms**（门槛 46）；检测侧 **22** 行（批次 `1796720244472`；`threshold` ×10.5 ≤ 上界 ×15.0、`aggregate.mean` ×10.0、`percentile.p50` ×14.3 ≤ ×20.0）、根因侧 **12** 行（批次 `1796720257222`；`conflicts` ×95.9，全对枚举预期 ×100 / 上限 ×130）；POC-16 三臂 prototype **44 ms** / formal-engine **205 ms** / formal-eval **40 ms**；CSV 现状 `p8-detect.csv` **155** 行、`p8-root-cause.csv` **85** 行、`p8-arm-e2e.csv` **28** 行、`build-time.csv` 46 / `cli-latency.csv` 40 / `kernel-types.csv` 287。**P9 未新增基线臂**（`perf:version` 自 P7 就在；Agent 面的性能画像缺口 ⇒ **R-86**） | 同轮 `13-baseline.log` + `docs/reports/baseline/*.csv` 尾批 |
| **发布面（本轮实测）** | `dist/jpa-2.0.0-aarch64-apple-darwin.dmg` **19 074 159 B**（可挂载，卷内自证 `product=2.0.0 database-schema=3 skill 包=10`）· `dist/JPA.app` **46 MB** · `dist/offline/jpa-2.0.0-aarch64-apple-darwin/` **92 MB**（`SHA256SUMS` **26** 项）。同目录仍有 bump 前的 `jpa-0.5.0-….dmg`（19 070 067 B）与 `offline/jpa-0.5.0-…/`——`make-dmg.sh` 不清旧版，且 **`dist/` 已入 `.gitignore`**（⇒ **D-355**），两者都不进仓库。`34-release-smoke` 判 **PASS**：离线包清单复算 **26/26** OK、Skill 包 sha256 复核 **20/20** 与仓库源逐字节同摘要 | 同轮 `34-release-smoke.log` 尾段 + `ls -l dist` + `git check-ignore -v dist/offline` |
| **轮次副作用件（随收尾 commit 入库）** | 门禁整轮覆写 `poc/reports/data/` 的 POC-02/04/05/06/07/08/10/11/15 console 与 JSON（tracked 侧可见 `POC-06-links.json` 671 增 / 671 删，`14-console-sync` 步）；`13-baseline` 追加六份 CSV 的本轮批次行；新开 `docs/reports/evidence/20261208T083843Z/`（43 份 log + `summary.txt` + `index.md`）与 `docs/reports/baseline/raw/20261208T085437Z/`；`docs/reports/evidence/index.md` 追加本归档条目。**本轮无轮外手工批次**（P8 曾有两批污染，本轮基线只在权威轮内跑一次） | `git status --porcelain`；同轮 `13-baseline.log` / `14-console-sync.log` |

## 1.1 版本口径裁定（本节是「P9 对外是什么版本」的唯一出处）

**裁定：本轮 bump 到 `2.0.0` 并同轮翻转导航。** `[workspace.package] version = "2.0.0"`（`Cargo.toml:13`，注释即引本条），`Cargo.lock` 全部 `jpa-*` 包同步为 `2.0.0`（无半 bump，由 `application/tests/architecture_guard.rs` 的一致断言把守 + 变异证明）。单跳而非 1.0.0→1.1.0→… 的理由：**没有任何已发布的中间版本**，SemVer 主版本跳允许（⇒ **D-309**）。九版本对象以 `ProductVersionInfo` 落 `contracts`，`database_schema_version=3` 由迁移代码权威输出而不手填（C5）。两个 Java 侧 `BRIDGE_VERSION` 同步为 2.0.0。**D-91/R-55 族就此闭环**：这是历轮第一次「版本 bump」与「导航翻转」同轮做完，不存在只做一半的状态。

**对外语义边界**：2.0.0 表示「Agent + Skill + 桌面/CLI 交付面自证成立」，**不**表示「可签名分发」或「跨平台已验」（⇒ §4.2 / R-84 / R-85）。

## 1.2 计数口径（固定四式，逐字沿用 P3~P8 §1.2）

```bash
LOG=docs/reports/evidence/<权威轮>/04-test.log
grep -cE '^test [^ ].* ok$' "$LOG"                       # passed
grep -cE '^test [^ ].* FAILED$' "$LOG"                   # failed
grep -c '^test result: ok' "$LOG"                        # 测试目标（含 Doc-tests 行）
awk '/^test result: ok\./{s+=$8} END{print s+0}' "$LOG"  # ignored
```

**本轮新增的第二式必须同时成立**（D-351/PD-119 的直接后果）：逐包聚合求和 == 四式 passed 总数。
`scripts/dev/p9-claim-count-audit.py` 一次跑两式并断言相等（实测 Running 段 **139** + Doc-tests 段
**38** == `test result: ok` **177** 行）。只按括号内 deps 名匹配会静默丢掉 38 个 Doc-tests 段，
于是求和永远对不上总数——这是本件自带的坑，已在脚本 docstring 里写明。poc workspace 同四式跑
`08-poc-test.log`。**文档里的任何「N 例」都不得再用 `grep -c '#[test]'` 得出**：本仓实测有
**10** 个文件的字面 `#[test]` 出现在注释或字符串里（`agent-core/src/guard.rs:2277`、
`application/tests/architecture_guard.rs:1306`、`diagnostics/tests/safety_experiments.rs` 等），
该动作系统性高估例数。

## 1.3 计划 §3 十个 Stage 的 DoD 逐项回扫（定稿审计，证据全部取到目标级）

本表是把计划里每个 Stage 的 **DoD 原句**逐条对回当前树的实证，而不是对回本文档的叙述（否则就是循环引证）。所有「N 例」均取权威轮 `04-test.log` 的 `test result: ok` 行逐目标复核，非源码 grep。

| Stage | 计划 DoD 要点 | 本轮实证 | 结论 |
|---|---|---|---|
| 0 | 入口文档定稿、poc-16 测试绿、主仓 40 步全绿、冻结集落盘 | 入口文档 §0~§8 节齐；`20261207T085349Z` 为 **40 步 PASS** 轮（Stage 0 出口自证）；`poc/poc-16-cli-skill/fixtures` 20 条 sha256 全 OK | 达 |
| 1 | 四式全绿、migration 6→7 例（含跳级）、guard 新测试过 | `migration` **7** 例 ok；`agent_crates_never_reach_storage` 在 `architecture_guard` **19 passed** 内；表数 65 / 76、EntityMapping 恰 **44** | 达 |
| 2 | serde 往返 + 拒绝型用例 + enum 卡数同步 | `entry_surface` **7** 例 ok；`enum_cardinality` 45 → **47**；未声明参数 / 伪造 evidence_id / 越权预算三类拒绝臂均有具名用例 | 达 |
| 3 | agent-core 单测 ≥30 例、planner 三终止臂 + 并列候选臂、NL 守护用例 | `jpa_agent_core` lib **78** 例（计划下限的 2.6 倍）；`no_natural_language_entry_point_exists` 驻树 | 达 |
| 4 | 06-003 §18.3 安全测试 11 项逐条有用例名、§18.4 九禁令在 Skill 层重申 | `agent-core/src/guard.rs` **22** 例（紧邻 `fn` 配对口径）；入口文档 §9 给九禁令在 Skill 层的落点分布 | 达 |
| 5 | 解析往返 / 非法拒绝 / 版本覆盖拒绝 / YAML↔JSON 双格式对账四族 | `jpa_agent_skill` lib **62** 例；`frozen_reconciliation` **12** 例 ok（C1 双源漂移的把守面） | 达 |
| 6 | 10 Skill 经 router 端到端打到真实现（零 mock）、exporter 产 10 包 + sha256 | `skills_e2e` **12** 例 ok；`shipped_matches_the_on_disk_tree` **7** 例 ok；`34-release-smoke` 内 sha256 复核 **20/20** 逐字节同摘要 | 达 |
| 7 | 12 页离屏测试全绿、CLI 新命令黑盒、三入口一致性正式臂 | `offscreen` 12 → **25** 例全绿；`skill_batch` **11** 例 ok；`poc16_formal_arm` app-cli **5** + app-desktop **4** 两包均 ok | 达 |
| 8 | HTML/PDF 语义一致、dmg 可挂载 + headless 启动、迁移三臂绿、`jpa version` 九对象 | `export_parity` **7** 例 ok；`34-release-smoke` **PASS**（挂载后卷内自证三行）；`upgrade_drill` **8** + `recovery_seven_items` **4** + 三臂迁移全 ok；`version_surface` **6** 例含失败分支真跑 | 达 |
| 9 | fuzz 第 9 目标 ≥120s 全 rc=0 + 注入反证、POC-16 复测、新增三步不靠 CONDITIONAL、两张验收表逐条、收口件齐 | 九目标合计 **1 686 673** runs 全 rc=0；`MUTANT-rc=1`（失败分支真出 artifact）；新增三步均纯 **PASS**；§18.5 **12** 行 + §8.6 **8** 行逐条在列（定稿实测行计数）；台账 109 数据行 / 矩阵 §3.10 / 本清单 / R-83~88 / 出口门十段全部落盘（**当前树 123 数据行 / 矩阵 §3.10~§3.11**，差额是 M9 之后的补账轮；按 **D-357** 不回改本行的轮内读数 ⇒ §5.1 第 13 条） | 达 |

另有两处计划口径与实测不同，**不以上表粉饰**：① 计划 §Stage 1 写 workspace 37→**39**，实际 **40**（C10 同轮拆 `report`，⇒ **D-338**）；② 计划 §5 只列 R-83~R-87 五条而落盘为**六条**（R-88 由 **D-339** 追加，因计划把 PDF 版面限制误写成已被占用的 R-86）。两处在入口文档 §15 / §19 与本清单 §5 均有偏差行，不靠回改计划文本消化（计划文件不得编辑）。

## 2. 工作包一览（13 / 13 ACCEPTED（含 CONDITIONAL 上限），官方名取 `JPA-09-002 §13`；台账 `docs/reports/JPA-P1-工作包台账.csv:98~110`）

| WP | 交付物与验收锚点 |
|---|---|
| WP-P9-001 Agent Context | `agent-core/src/context.rs` **10** 例：六类上下文投影齐备（User/Target/Analysis/Session/Asset/Execution）；JPA-01-013 §9.2 六任务的必需上下文落成完整性检查表，缺失走「询问 / 说明限制」两分支而不自行构造；可信度五分法直接复用 P8 `EpistemicStatus` 六态且不建第二套（守护用例 `epistemic_status_is_not_reimplemented`，**D-317**）⇒ 无自然语言入口（O3），Agent 链当前同步执行不进 `jpa-task` 调度器 |
| WP-P9-002 Agent Planner | `planner.rs` **15** 例：`planner_is_a_pure_function_of_its_input`、`pfm_table_has_twelve_rows_and_routes_the_six_tasks`（PFM-01~12 十二行）、`seven_termination_conditions_short_circuit_in_spec_order`、`budget_lines_are_a_replayable_ledger`；并列候选如实输出而不静默择一。计划对象只生成不执行（沿用 P8 O5/C6 口径） |
| WP-P9-003 Agent Tool Contract | `contracts/src/tool.rs` **8** 例：`ToolDescriptor` 十二契约字段 + `CapabilityInput`/`CapabilityOutput` + `ResultStatus` 八态（`PARTIAL` 与 `INCONCLUSIVE` 分开钉）+ `SKILL_*`/`CAPABILITY_*` 十五错误码映射；fuzz 第 9 目标 `tool_call_input`（C7/**D-346**）配 **24** 条入库种子 + `agent-skill/tests/fuzz_seeds.rs` **7** 例全双向集合相等；目标绑 `contracts`+`agent-skill` 而非 `agent-core`（拖入存储层会稀释有效探索，§22.1） |
| WP-P9-004 Evidence-aware Agent | `evidence.rs` **11** 例：`evidence_must_be_attested_by_the_platform`、`verify_issued_by` 三态；结论必须携带平台签发的 Evidence ID，伪造与缺失两态都拒；`EvidenceRef` 走统一输出契约且与第 9 fuzz 目标同源。证据指向既有落库面，**不新增第二套证据表**（D-291 沿用） |
| WP-P9-005 Agent 安全控制 | `guard.rs` **22** 例覆盖 06-003 §18.3 十一项具名用例（工具白名单 / A0~A4 闸门 / 八项审批请求对象只出不执行 O9 / 提示注入八族语料 / 身份伪造 / 自治自抬 / 重放拒绝）；§18.4 九禁令在 Skill 层重申（`skill_docs_restate_the_nine_prohibitions.rs` **6** 例）且审计失败 fail-closed。**PD-115** 披露一处 fail-open 形：`risk_level` 为自由文本，词表外值一律判「不需审批」（未类型化） |
| WP-P9-006 Skill Framework | `agent-skill` src **62** 例（manifest 8 / registry 7 / loader 7 / validator 11 / invocation 13 / exporter 10 / shipped 4 / lib 2）；YAML↔JSON 双格式同源（C1）由 `frozen_reconciliation.rs` **12** 例把守；registry 版本不可静默覆盖；生命周期 validate→route→permission→execute→normalize→audit 每段有反证；ADR-010 定稿；词表单点收敛复用 `RISK_LABELS` 与 `parse_semver`。**D-348**：`parse_semver` 缺位补零 + `v` 前缀容忍 + 第四段丢弃，版本别名可绕文本键的覆盖守护 |
| WP-P9-007 分析类 Skill | 八个分析类 Skill（jvm-inspection / cpu-analysis / memory-analysis / gc-analysis / thread-diagnosis / lock-diagnosis / trace-analysis / performance-report）全部经 agent-core router 端到端打到真实现出口（`every_skill_reaches_a_real_outlet_end_to_end` + `assert_walked_the_whole_chain`，零 mock）；**19** 能力注册表映射既有 service；`shipped_matches_the_on_disk_tree.rs` **7** 例；exporter 产 **10** 包 + sha256 清单。能力面不新增分析算法，只重绑既有出口（C4：`agent-skill` 不依赖 `application`） |
| WP-P9-008 诊断类 Skill | root-cause-investigation / performance-regression 两包；O6 限制披露原文透传不升格（`diagnostic_skills_pass_their_limit_disclosures_through`）；六态认识论地位与 A1 封顶沿用 P8 判定，不因包 Skill 而改写。A1（历史案例检索）未达**继承**（P8 清单 §4.2 第 8 条 / R-82） |
| WP-P9-009 Desktop 完整化 | nav 重写为 **12 页全 Live**（C2：Overview/JVM/Monitoring/Profiling/Memory/Threads/Traces/Diagnostics/Investigations/Reports/Agent/Settings）；九新页接既有 service 真出口；离屏测试逐页覆盖全绿（`app-desktop/tests/offscreen.rs` **25** 例 + 页集钉死 `navigation_lists_twelve_items_in_spec_order`）；Agent 页只展示会话/计划/审批/证据引用，不接 LLM（O3）。真人点击链路未做，臂内为库内 offscreen |
| WP-P9-010 CLI 完整化 | `jpa skill list/run`、`jpa batch run --plan`（JSONL 任务流）、NDJSON 事件流（06-002 §21）、退出码全表对账（§23.1，单点归属 `contracts`，**D-329**）与中断任务重启恢复演示；黑盒 `app-cli/tests/skill_batch.rs` **11** 例走真二进制 `assert_cmd`；`jpa release` 子命令**只验不装**。批量执行仍是前台同步语义（§22.5 第 6 项限定） |
| WP-P9-011 跨平台构建 | **CONDITIONAL（C8）**：triple 矩阵表（`JPA-P9-目标平台矩阵与跨平台缺口.md`）+ `scripts/release/build-matrix.sh` 干跑校验（产预期制品清单与缺口）+ 兼容层 `cfg` 审查 + `.github/workflows/ci.yml` 三 OS 矩阵复核。本轮只在本机 `aarch64-apple-darwin` 真跑，其余臂仅到「预期制品可复算」⇒ **R-84** |
| WP-P9-012 安装与升级 | `ProductVersionInfo` 落 contracts 且 `jpa version` 输出九版本对象（`app-cli/tests/version_surface.rs` **6** 例含失败分支真跑）；`.app` bundle + `hdiutil` 打 `.dmg` 实测可挂载且 headless 启动 RC=0；离线升级包八项（`application/src/upgrade.rs` **19** 例 + `jpa release` 只验不装）；storage v0/v1/v2→**v3** 三臂迁移演练 + `backup_record` 备份回滚 + 07-010 §13.5 恢复验证七项（`storage/tests/migration.rs` **6 → 7** 例）。**R-85**：无证书离线分发（codesign/notarize 判 Unsupported、首启被 Gatekeeper 拦） |
| WP-P9-013 正式发布验收 | 门禁新增 `33-poc-16` / `33b-poc-16-selftest` / `34-release-smoke` 三步（**40 → 43**）且判定分支先真跑失败分支再起轮；POC-16 正式臂复测同一冻结集判 **PASS_WITH_LIMITATIONS**（§22.4）；06-003 §18.5 十二项与 JPA-00-005 §8.6 八项逐条判定（§22.5）；出口门复算件 `scripts/dev/p9-exit-gate.sh`（十段 + 七b/七c）+ 常驻检查器三件（`shell-var-swallow.py` / `p9-case-name-audit.py` / `p9-claim-count-audit.py`） |

## 3. PoC 与裁定（O5 的 CONDITIONAL 执行面）

| 件 | 结论 | 关键读数与不得越界的口径 |
|---|---|---|
| **POC-16 原型臂**（`poc/poc-16-cli-skill`，Stage 0） | **PASS(CONDITIONAL)** | 零 `jpa-*` 依赖（只用既有 `serde`/`serde_json`，O7 白名单之外的两个依赖也不引）；冻结集 = **10** manifest + 3 一致性场景落 `poc/poc-16-cli-skill/fixtures/`，`frozen-manifests.sha256` **20** 条 `shasum -c` 全 OK；**冻结后不得回改**（O5），正式臂只允许「读同一集」 |
| **POC-16 正式臂**（Stage 9，三入口三角形） | **PASS_WITH_LIMITATIONS**（§22.4） | Desktop / CLI / Skill 三入口对同一冻结 manifest 的解析结论必须一致；本轮闭合的是**两半**（CLI↔Skill↔数据面），第三半（真机 Desktop 点击）只在库内 offscreen 层复现 ⇒ 限制项，不得写成「三入口全实测一致」。§22.4 还记录了本清单查出的**假引证缺陷 D-350**（文档用例名 `malformed_…` 查无此人，实名 `malicious_skill_metadata_risk_label_is_rejected`） |
| **POC-16 的挂账** | 未闭环项如实保留 | GD-P30 夹具（jdk8 传统格式）为跑正式臂而新增，落 `tests/fixtures/gc/poc16-case-gc/` + `INDEX.csv` 登记 + `verify.sh` 通过；**用户已明确拒绝**对 `crates/application/tests/gc_pause_probe.rs` 与该夹具的两处改动，这两处按拒绝状态保留、不得读成已改 |
| **POC-17 / POC-18** | 沿用 P8 判定，本轮不复测 | P8 的 A1 四项判红（P 0.667 / R 0.462 / Top-1 0.143 / Traceability 0.800）**不因包成 Skill 而改写**（O6 透传）；POC-18 跨平台仍只到干跑（C8） |
| **裁定 C1~C10 的后果件** | **`JPA-ADR-010`** | 「Agent 确定性规划与 Skill 双格式同源」九要素定稿（C1 双格式同源 + C4 契约落 contracts + O3 无 NL + O9 审批对象只出）；ADR 序列到 **010**，`ADR-011` 只是号池里的「下一轮起点」自引用，**不存在该文件** |

## 4. M9 出口条件判定表（对照计划 §Stage 9 与 06-003 §18.5 / JPA-00-005 §8.6）

| 出口条件 | 判定 | 依据 |
|---|---|---|
| 13 个工作包全部 ACCEPTED | **满足**（含 2 条 CONDITIONAL 上限） | §2；台账 `:98~110` 十三行状态列 |
| Agent 上下文/计划/工具契约/证据/安全五件成立 | **满足** | agent-core lib **78** 例 + entry_surface 7 + skills_e2e 12，全部经权威轮 `04-test.log` 复算 |
| Skill 框架 + 10 Skill + 19 能力端到端 | **满足** | `every_skill_reaches_a_real_outlet_end_to_end`（零 mock）；exporter 10 包 sha256 |
| Desktop 12 页 + CLI 完整化 | **满足（功能面）** | offscreen 25 例逐页绿；`skill_batch.rs` 11 例走真二进制。性能面未压测 ⇒ R-86 保留 |
| 跨平台构建（07-010 §5.4） | **CONDITIONAL** | C8：本机真跑一臂，其余仅预期制品可复算 ⇒ R-84 |
| 安装与升级（07-010 §13.5 / §6.2） | **满足（功能面）+ 信任面不成立** | `.dmg` 挂载 + headless 启动 RC=0；三臂迁移 + 回滚绿；签名/公证显式 `UNSUPPORTED` ⇒ R-85 |
| report crate 拆分（C10） | **满足** | `crates/report`（jpa-report）lib **23** + tests **38**；roster 39 → **40**；纯渲染迁移，用例名不变 |
| 版本 2.0.0 + Cargo.lock 一致 + nav 翻转 | **满足** | §1.1；一致断言 + 变异证明 |
| fuzz 第 9 目标 + 基线 ≥120 s + 注入反证 | **满足** | 9 目标全 rc=0（合计 **1 686 673** runs）；`tool_call_input` 注入反证出 artifact 后回滚复跑 0 件（§22.1/§22.2） |
| 门禁 43 步权威轮全绿 | **满足（见 §1 首行）** | 43 = 41 项既有 + 3 新增 − 1（`15-redact-scan` 与 `20-fuzz-smoke` 排最后两行）；判据以 `summary.txt` 步数行计 |
| 「自然语言创建任务」（JPA-00-005 §8.6 第 1 条） | **不满足（已登记）** | O3 明确不做，`D-314`；不得被读成「实现待测」 |
| 06-003 §18.5 十二项发布验收 | **逐条判，10 满足 + 2 限定** | §22.5；两格限定即第 6 项（同步执行）与第 11 项（版本别名，D-348） |

### 4.1 M9 结论

**PASS_WITH_LIMITATIONS（版本 2.0.0 已 bump 且导航同轮翻转，但发布信任面不成立）**。判据：13 工作包全 ACCEPTED（2 条 CONDITIONAL 上限）、43 步权威门禁 PASS 且 FRESH、九目标 fuzz 零新崩溃 + 第 9 目标注入反证预言机有效、`.app`/`.dmg`/离线包/三臂迁移/恢复七项全部真跑到 RC=0、C1~C10 十条冲突全部 Stage 0 落盘无临场猜。**限制六条**：(1) **无 Developer ID 签名与公证**（R-85，`spctl` 实测拒、`Signature=adhoc` 不是 Developer ID），首启被 Gatekeeper 拦；(2) **Win/Linux 未真机验证**（R-84，仅到预期制品清单）；(3) **无自然语言意图入口**（O3/D-314，§8.6 第 1 条判不满足）；(4) **A1 未达继承**（R-82，Skill 化不改变 P8 算法精度判定）；(5) **Desktop 12 页无性能基线**（R-86，功能绿不等于帧率/内存达标）；(6) **提示注入防护不可证全**（R-87，八族语料不能证明不存在第九族）。另有一条工程面自证：本轮**两个权威轮先后以不同方式失效**（D-349 计数漂移、D-352 收尾陷阱），第三个才作权威——见 §5.1。**M9 ≠ 可签名分发**；对外须同时披露 §4.2 六项。

### 4.2 未达成项（属下一轮，不得被读成本轮已完成）

1. **签名与公证臂**——需要 Apple Developer 证书与网络公证，本机离线不可得（R-85）；本轮只做到 sha256 清单 + 结构化 Manifest 的补偿控制。
2. **Windows/Linux 真机运行面**——无真机与交叉工具链，`build-matrix.sh` 只产「预期制品 + 缺口」（R-84，C8 已裁 CONDITIONAL 而非 PASS）。
3. **自然语言意图入口**——O3 本轮不做，`LanguageModel` 类接口不存在且有守护用例钉住；这是**产品定义缺口**不是实现欠账。
4. **Agent 链的异步调度**——`jpa batch run` 与 Skill 执行仍是前台同步语义，未接 `jpa-task` 调度器（§22.5 第 6 项）。
5. **`risk_level` 类型化**——自由文本 + 词表外判「不需审批」是 O9 的 fail-open 形（PD-115），需要枚举化 + `#[serde(other)]` 兜底才闭环。
6. **Desktop 帧率/内存基线**——12 页全 Live 后无性能画像（R-86 性能面保留开放）；`analysis-root-cause` 的外部导入结论 JSON 独立 fuzz 目标亦未建（第 9 目标是 `tool_call_input`，覆盖面部分重叠但不等价，R-88 族的教训）。
7. **真人点击链路与可访问性**——offscreen 是库内渲染，不等于 UI 验收。

## 5. 偏差（编号池：本阶段 D **305~358**、PD **104~124**、R **83~88**（6 行）、ADR 到 **010**；行数以 `scripts/dev/p9-exit-gate.sh` 段一数值序复算为准；逐条住入口文档 §6/§9~§22）

| # | 偏差（代表性） | 处置 |
|---|---|---|
| **D-305 / C1** | 06-003 §4.2 `manifest.yaml` vs 07-010 §6.4 `manifest.json` 两套 | 内部以 YAML 为唯一源、exporter 同步产 JSON，同一 `SkillManifest` 序列化；`frozen_reconciliation` 12 例防双源漂移；R-83 承风险 |
| **D-310 / C7** | fuzz 第 9 目标选型（root-cause 导入 JSON vs Agent 工具输入） | 选 `tool_call_input`（绑 contracts + agent-skill，不绑 agent-core）；P8 清单 §4.2 第 5 条挂账闭环 |
| **D-326** | egui 只排版视口内的行 ⇒ 12 页体量不能按「全量渲染」验收 | 列表 + 界内披露降级，登记 R-86；不按「渲染全部」写口径 |
| **D-331~D-335** | GC 真出口的 STW 双计、`collector` 回落过宽、同周期双 CYCLE、jdk8 传统格式三处解析缺陷、「算不出」与「无 GC」不可分 | 逐条修 `parser-gc-log` / `analysis-gc`，冻结值对齐 POC-11；回归 parser-gc-log / analysis-gc / application 全绿 |
| **D-338 / D-339** | 计划 §4 计数总表 P9 目标写 roster **39**，而 C10 拆分后实测 **40**；计划把 PDF 图表限制登记为 R-86，而该号已被 Desktop 体量占用 | 号池当轮复算优先于计划字面值；PDF 面迁移为 **R-88** 并在风险表写明「计划原写 R-86」 |
| **D-344** | 交付文档里 `.app` / dylib / `CFBundleExecutable` 三处制品名写错 | 一律取仓内可执行真名重跑发布三脚本（RC=0）后回写 |
| **D-346** | 第 9 目标接线面有三处「只在某一边存」 | `fuzz/Cargo.toml` + `FUZZ_TARGETS` + `seed-corpus.sh` 同改，由集合相等断言与 `wp_p9_009_corpus_directories_match_the_fuzz_targets` 双向把守 |
| **D-347** | 门禁脚本 16 处「变量名后紧跟全角标点」在 bash 3.2 + UTF-8 下被吞进变量名 | 常驻件 `scripts/dev/shell-var-swallow.py`（四道排除 + 八条形变 selftest），交付面命中收敛到 **0** |
| **D-349** | P8 钉死的 `targets.len()==8` 未随第 9 目标前进 ⇒ 首个权威轮 04-test 判红 | 改 9 并追加 `contains("tool_call_input")`；教训是**计划 §4 总表是改完后逐条回查的检查清单，不是改动清单** |
| **D-350** | **判据自己错**：文档用例名假引证 + 沿用 p8 的 `split(',')` 台账列数判据假红 | 用例名改实名；段二改 `csv.reader`（真 CSV 语义下 110 行全 14 列）；常驻件 `p9-case-name-audit.py` + 变异证明 |
| **D-351** | 本轮写进 §3.10 的模块级例数用 `grep -c '#[test]'` 得出，三格偏高 | 判据换成「权威轮日志逐包聚合 + 紧邻 fn 配对且递归 + 求和互校」；常驻件 `scripts/dev/p9-claim-count-audit.py`（LOG 22 格 + TREE 13 格 → **D-356 补两条归属断言后 15 格** + 求和 2 组），接入出口门七c |
| **D-352** | **第二个权威轮死于本轮新增步自己的收尾陷阱**：`trap … RETURN` 在 bash 3.2 泄漏到调用方返回，`set -u` 下引用已出作用域的 `local mount` ⇒ 轮断在 41 步（缺 15/20 两行、无收尾行） | `release_detach` 两道自带（`${mount:-}` 空即 no-op + 动完 `trap - RETURN`）；反证 `.scratch/probe-gate-34.sh` 抽真件 1..1254 行跑新旧两臂（修后 STILL-ALIVE + 残留挂载 0，旧版重现同一行号报错） |
| **D-353** | 出口门复算件「自动取最新归档」在第三轮在跑时回退到 Stage 0 的 40 步轮 ⇒ 22 格假不符（错因被伪装成文档错） | `complete()` 只取有 `^结论=` 的归档 + 新增「归档不得晚于仓内代码」互校（报 `[陈旧]`）；新鲜度量的定性部分由 **D-356** 重写；入口文档 §22.6 第 5 项 |
| **D-354** | 判据件自己也用了刚被禁的动作：`p9-exit-gate.sh` 段七还在 `grep -c '#\[test\]'`；本清单 §6 与 §22.6 的表格单元里写了未转义竖线 | 段七改配对式；文档改写为「竖线行」描述；复跑当时 `检查 12 份 / 119 表 / 缺陷行 0` 与 `具名引用 73 个 / 未解释嫌疑 0`；M9 定稿复跑为 **122 表 / 缺陷行 0** 与 **78 个引用 / 0 嫌疑**（表数与引用数会被后续登记继续抬高，属 **PD-101** 自指，不得拿旧读数当终值） |
| **D-355** | **忽略清单从未含 `dist/`**，而历轮文档与 `quality-gate.sh` 注释都写着「发布产物不入库」：`git ls-files dist` = 0 而 untracked = **67 个文件 / 175 MB**，且新旧两个 dmg 共存 | `.gitignore:85` 加 `dist/` 一条 + 注释引本偏差；四测全中（规则命中 / untracked **544 → 477** / dist 残留 **0** / 负控 `docs/reports/evidence` 仍 **222**）；**不删盘上旧 dmg** ⇒ 属防护缺失而非功能缺陷，入口文档 §22.6 第 7 项 |
| **D-356** | D-353 里补的新鲜度闸**抄了 mtime**，而 `scripts/baseline.sh:176` 为了测增量构建臂故意 `touch crates/kernel/src/lib.rs`（内容不变）⇒ 权威轮自己把复算件打红，且处置文案会诱导再起一轮（自触发循环） | mtime 只做粗筛，定性回内容：`*/src/*.rs` 比 `src_digest`（与门禁逐字同口径，shell 两侧互校同得 `edf20faad9142fb1`）、其余 `.rs` 比 `git diff --quiet <轮内 commit>`；命中即打 `[良性]` 不计不符。另 `TREE_CLAIMS` 补两条归属断言（`enum_cardinality` 住 **domain** 而非 data-access、`entity_store` 住 data-access）；入口文档 §22.6 第 8 项 |
| **D-357** | P8 常驻审计件 `p8-decomposition-audit.py` 把「现值」读成**当前工作树**，而它审的是 P8 §3.9 的历史声称 ⇒ P9 一拆 report、一加 domain 用例，同一份**没人动过**的 P8 文档上先报 `FileNotFoundError` 崩件（DELTA 段根本没跑）、再报「声称 317 / 实测 332」 | 现值改钉 P8 落盘 commit `945a9a3`（实测该树下 317 / 89 / 4 / 6 与 §3.9 逐字一致），**不改 P8 文档也不改清单路径**（那是覆写取证）；另加判据 (c) 迁移对账 + 缺件降级（崩件 → 该项不符），复算项 9 → **11**；反证：`… 42c18b8 WORKTREE` → 两条 FAIL / rc=1，默认锚点 rc=0；入口文档 §22.6 第 9 项 |
| **D-358** | `p9-exit-gate.sh` 只 `echo` 各子件 rc 而**从不聚合**（结尾是一句 `echo`）⇒ 整件永远退 0，日志里 `EXIT-GATE-rc=0` 与 `LREF-rc=1` / `DECOMP-rc=1` 并存（**PD-99** 在判据件自身上的复发）；同轮另查出段四哨兵 label「期望各 1」实为结构性的 **2**、段六取的是 `grep` 而非 `shasum` 的 rc | 全件加 `BAD` + `tally()` 站点、收尾按退码；段二 / 段三 / 段四 / 段八的只读数抬成断言（台账 109 / WP-P9 13 / 非 14 列 0 / §3.x 10 / 风险 87 / R-83~88 六行 / fuzz 9 / 四判据 / `src_digest` 现算==轮内）；段六改三事同校，实测篡改一个包 → 旧判据 rc=0 而新判据 shasum rc=1 / OK 19 ≠ 条目 20 / 失配 1；反证：步数期望改 44 → **rc=1**；入口文档 §22.6 第 9 项 |

### 5.1 自审命中（定稿核对中命中并就地改）

1. **§22.1 语料数「199 条」与 `find fuzz/corpus -type f` 得 200 件**看似矛盾：查明是口径差（根 `README.txt` **37 356 B**），逐目录 9 段求和 == 199 / 2 443 951 B 精确对账 ⇒ 不是 fuzz 回写，改为双口径同时披露。
2. **§22.1 曾写「795 147 runs/131 s」而表内是 141 s**：同一节内自相矛盾，已按会话日志改 141。
3. **追溯矩阵 §3.10 的三格模块例数是高的**（**D-351**）：`guard.rs` 23→**22**、`architecture_guard` 20→**19**、`jpa_report` src 9→lib **23**；纠正后两个细分求和各自回到包级真值（10+15+18+22+11+2 = **78**、6+3+5+9 = **23**）。
4. **本清单草稿曾把 offscreen 写成 4 例、CLI 黑盒写成 5 例、WP-P9-012 的 blocker 写成 R-83**：落盘前逐条实测改为 25 / 11 / **R-85**（R-83 是 Skill 双格式漂移）。
5. **入口文档 §22.5 的用例名假引证**（**D-350**）：`malformed_…` 查无此人，实名 `malicious_…`（`guard.rs:1725`）。
6. **`md-table-check.py` 的默认清单只列 P8 那批**：P9 新开的十几张表从未被校 ⇒ 已补四份 P9 交付件（含本清单）并让「缺文件也计 bad」；定稿实测 `检查 12 份文档 / 119 张表，缺陷行 0`（后又因 §22.6 第 9 项与 §22.7 / §22.8 新开三张表而进到 **122 张**，再因本清单新增的 **§1.3** 回扫表进到定稿复跑的 **123 张**，同样只退绿不退红）。上一次报的是 `11 份 / 106 张`，差额是本清单入列带进的表加上 §1 新开的那一张——**表数不得沿用旧读数**；且本条本身就是该检查在定稿时拦到的唯一命中（表格单元里写了字面竖线，已改为「竖线行」描述）。
7. **正文里混进过若干「汉字之间夹空格」与错字**（例：某标题的「输入」二字中间被断开、某处的「扫描」写成「扇描」）：已逐个清掉。定稿以正则 `[CJK] [CJK]` 复扫四份 P9 交付件（本清单、入口文档、目标平台矩阵、POC-16 报告）命中 **0**；本轮该扫描唯一的一次命中就出现在本条自身——引用缺陷原文时把带空格的形写进了文档，因此本条改为不逐字引用的描述式写法（同类自指陷阱与 **D-351** 同构：判据跑在自己写的引用上）。该复扫已固化为出口门新增的 **七d** 段（四份文档缺件也计 bad）。
8. **出口门复算件把「基准拿错」伪装成「文档写错」**（**D-353**）：自动选档拿到 Stage 0 的 40 步轮，于是 22 格全报不符——第一反应几乎必然是去改文档里的例数。处置是给判据加「完成性 + 不早于代码」双闸，让失败的**第一行就是成因**；同族的 **D-354** 提醒：刚写进纪律的禁令（禁 `grep -c '#\[test\]'`）在同一个 `scripts/dev/` 目录里还留着一条，纪律落成常驻件时必须回头扫自己一遍。
9. **上一条的双闸自己又新挖了一个坑**（**D-356**）：拿 mtime 当新鲜度判据，而权威轮的 `13-baseline` 步会 `touch crates/kernel/src/lib.rs`（`scripts/baseline.sh:176` 的增量构建臂，内容一字不变）⇒ 复算件在**正确的事实**上报「陈旧」，且它的处置文案写着「必须对新归档重跑」，照做就会陷入「起轮 → touch → 再报」的循环。修后 mtime 只粗筛、定性回内容（`src_digest` 或 `git diff`），并用「改一个真内容」的反证证明新判据既不误放也不误杀。**教训并进 PD-123：任何读工作树状态的判据，落盘前先问一句「权威轮自己会不会触发它」。**
10. **本轮第一次把出口门整体跑到底，才查出它自己就是假绿源**（**D-357** / **D-358**）：前面几轮都只看单件，而单件的 rc 被 `| tail -1` 吞得只剩一行——直到日志同时给出「整件 rc=0」与「两条子件 rc=1」才裸露。同一轮还发现自己的文档读数写错过一格（§6 曾写七c 为 **LOG 24 格**，而审计件自己报 **22**）——它是本条清单要拦住的那类「把上一版的读数当现值」的形状，此处按现算回改。**教训并进 PD-124：判据件自身也是被审面，而「最后一道门」必须能退红。**
11. **§1 体积行差点把「推算」当「实测」写进表**：定稿回填 porcelain 时，第一版只按两式相减就写下「差额全部住在 `docs/` 与 `scripts/dev/`」；随后逐文件实取才发现仓根另有 `.gitignore` / `Cargo.lock` / `Cargo.toml` 三件，且 `docs scripts` 侧实为 **15 文件 / +650 / −36**——**差额构成那句是错的**。改正后三段可加性精确成立（当时的 15+3 = 18、650+176 = 826、36+39 = 75；这组读数随后被第 12 条的清理移动为 23+3 = 26、650+186 = 836、36+39 = 75，**现行值以 §1 为准**）。同时一个反向发现：「111 个文件」在定稿复算时**一字未变**（其后因第 12 条进到 **122**，但两侧行数仍一字未变），原以为它陈旧了——那其实是我把全仓口径当成了它的现值。形状已由 **PD-119**（派生读数不得取代实测）与 **PD-101**（旧读数不得当现值）覆盖，不新开编号，以免扰动 §22.8 已定的号池终登记。
12. **定稿后的一次跟踪面清理：19 件 `.class` 退出跟踪**（沿用 **D-222 / PD-85** 已写明的口径，**不新开编号**）：复算 `git ls-files '*.class'` 得 **19**，分三族——`docs/reports/evidence/<STAMP>/POC-14-E-arm-lite/classes-{g,nog}/TraceTarget.class` **8** 件（门禁 step 28 现跑 `javac` 的落点，由 `poc/poc-14-diag-safety/src/main.rs:142-143` 按 `--out` 建目录，每轮重生成）、`poc/poc-12-trace/fixtures/classes/` **10** 件（POC-12 报告的步骤①由 `javac` 编译 `java/` 产出）、`poc/poc-11-analysis/classes-vp/VThreadPools.class` **1** 件（`collect-vp.sh:11` 的 `CLASSES` 输出目录）。四组源件 `.java` 全部在库，字节码不是交付物——**D-222 / PD-85** 早写了这条，但 `.gitignore` 当时只**按路径补了三条**（`poc/reports/data/**`、`crates/**/java/classes/`、`tests/fixtures/workload/classes/`），没覆盖上面三族，于是它们一路跟进了四次 commit。形状与 **D-355** 同一：**按路径逐个补的排除规则必然漏，口径得落成一条全局规则**。处置：`.gitignore:71` 加全局 `*.class`（无需 `!` 撤销，清理后 tracked 集内 `.class` 已归零）+ 对 19 件 `git rm --cached`（**盘上一件不删**）。四测全中：`git ls-files '*.class'` → **0**、`git check-ignore -v` 三族各命中 `.gitignore:71`、逐件 `[ -f ]` 复算盘上缺失 **0** 件、负控为证据面 `git ls-files docs/reports/evidence` 下 `.log` 仍 **728** 与 `tests/fixtures` 仍 **339** 与两份 72 MB 的 `POC-14-E-arm*/POC-14-E-arm.json` 仍跟踪（它们是 **D-222** 逐字段引证的证据本体，不得当产物清）。顺带查出一格**不是缺陷**的差：P6 清单写的跟踪夹具 **338** 钉到 P6 收口 commit `c0e88a7` 复算恰为 **338**，现值 **339** 的唯一差是 P7 `bb48024` 新增的 `tests/fixtures/monitor/jdk21-fixture.json`——历史快照有效，**不改 P6 文档**（**D-357** 纪律在此的正用）。清理移动了 §1 三处读数（porcelain 167 → **186**、限定口径 111 → **122** 文件、全仓 129 → **148** 文件）已按现值回改；**两侧行数 +7 502 / −9 116 与 −9 191 未动**，因 git 对二进制件在 numstat 里记 `-`。另有三项复核确认**无需动**：`.gitignore` 与索引无冲突（`git ls-files -i -c --exclude-standard` = **0**）、无 `.DS_Store` / `.swp` / `.orig` / `.bak` 跟踪件、porcelain 里那 **11 个 ` D`** 不是漏清理而是 C10 / **D-338** 把 `crates/application/src/report/` 整目录拆为独立 crate 的真实删除，随收尾 commit 落盘即可。

13. **M9 之后的补账轮使本清单三处「109 数据行 / 110 行」陈旧**：台账由 109 进到 **123 数据行**（追加 14 行住 111~124，成因、逐行内容与列语义差异住追溯矩阵 **§3.11**）。已改的是 §1 第⑧项、**§1.3** 的 Stage 9 行、§6 证据索引行三处，写法是**轮内读数与当前树读数双写**而不是覆盖——只留 123 会把 P9 轮「96 → 109」的增量事实抹掉，而那是 §5 偏差行的取证面；只留 109 则§1 号称「易变数唯一权威」却与当前树不符。配套把出口门 **段二** 的只读数抬成断言：数据行 109 → **123**，新增「WP 行 **120** 全 ACCEPTED」与「保留 `DONE` 的只应是 **3** 个 POC 行」两条，**段三** 的 §3.x 小节数 10 → **11**。断言不动的后果就是「改了台账 14 行而全仓没有任何判据退红」——**D-358** 在文档侧的同形。
14. **入口文档 §22.7 的「清单 §4.2 的六项」是假引证**：按 `^\d+\. ` 在 §4.2 区间逐行实取得 **7 条**（签名与公证、Windows/Linux 真机运行面、自然语言意图入口、Agent 链的异步调度、`risk_level` 类型化、Desktop 帧率与内存基线、真人点击链路与可访问性）。已把该句改为「七项」并逐条列名。得记的是**为何错**：`docs/release/RELEASE-NOTES-2.0.0.md` §5 从一开始就是七条且与 §4.2 逐条对上，错的只是入口文档里那句交叉引用 ⇒ **交叉引用的条数必须回抄被引件，不能凭写它时的记忆**（同族：D-350 的用例名假引证也是引用端失守而不是事实端）。该句逐条列名时带进一个反引号包住的 `risk_level`，使段七b 审计的候选标识符从 **78 → 79**；它不是用例名而是字段名与 manifest 键（`crates/contracts/src/tool.rs:521`），已进审计件的 `EXPLAINED` 表并附位置，复跑 **未解释嫌疑 0 / rc=0**——这是「判据跑在新增文本上」的常规而非例外，改一句交叉引用就得重跑一次七b。
15. **夹空格复扫的被扫面 4 份 → 9 份，而 `docs/release/QUICKSTART.md` 有意不入列**：出口门 **段七d** 现覆盖四份 P9 交付件加追溯矩阵、排期基线件、README、发布说明、故障排查文档，定稿复跑 **9 份 / 命中 0**。上手文档不入列是**裁定而非遗漏**：它的 §4 与 §7 里的输出片段是从真二进制逐字粘贴的，唯一的一处命中就住在命令原文内，把它加进清单只会迫使改动引用原文——那比正文夹空格本身错得更多。理由已写进脚本注释而非留白（留白会被读成「忘了」）。
16. **`md-table-check.py` 默认清单 12 → 17 份 / 123 → 146 张表**：新落的五份文档（README、发布说明、上手、故障排查、排期基线）全部入列，复跑 **缺陷行 0**（新五件合计 **22 张表**）。这是 §5.1 第 6 条的**同族复发**：上一轮刚把「默认清单只列 P8 那批」当缺陷修掉，本轮新件又差点没入列。成因不是没读到那条，而是「新增交付文档」与「入列」仍是两个动作且无常驻件把它们绑住——该检查对**缺件**计 bad，对**未列入**静默，所以只有数表能看出来。
17. **正式排期基线件有两处刻意不做**：① **不占 `JPA-P0-004` 这个号**——计划 §4.1 第 4 行的 `WP-P0-004` 是「Rust 工程技术验证 → 执行模型 ADR」，而「正式排期基线」在计划里是**阶段级交付物、不挂任何 WP 行**，写成编号件会让读者以为排期件是那个 WP 的产出，故按 `JPA-P0-技术风险登记表.md` 的非编号形态命名（第一版确实叫 `JPA-P0-004-正式排期基线.md`，落盘当轮自查撞号后改名并重写）；② **不新开编号**——它披露的「P7 / P8 / P9 共 **37 行** `Actual Start` 与 `Actual Finish` 全为空」是台账的完整性缺口，但 §22.8 的号池已终登记，故只在排期件 §11 与本条两处披露，再加出口门段二一条 `37` 的断言把缺口钉住。
18. **P9 收尾 commit 已落盘，§1 的两处体积读数与 §8 第 8 条因此过期**：`daac955`（2026-12-08 18:04，**721 文件 / +75 711 / −5 375**）把三个新 crate 与全部交付件入库，于是现值是 `git status --porcelain` = **9 行**（4 `A` / 1 `M ` / 1 `MM` / 2 ` M` / 1 `??`）、`git ls-files --others --exclude-standard` = **1 个**（本清单定稿后新落的排期件），代码面 `git diff --numstat -M HEAD -- crates fuzz tests poc` = **0 文件**。按 **D-357** 不回改 §1 的 589 / 186 与 §8 第 8 条的原句——它们记的是定稿时的树，不是现树；本节就是那两处读数的现值登记处。
    18b. **上面那组「9 行 / 1 个」也已成历史现值**（2026-12-08 20:39 再登记）：计划 §4 对账的全部增量已随**本行所在的这一笔收口 commit** 入库（**13 个文件 / +1 140 / −80**，含仓根 `README.md`、`docs/release/` 三件、`JPA-P0-正式排期基线.md`、台账补账与四件判据件修正；按仓库惯例不引用自身 hash——一笔提交写不进自己的号，取号看 `git log -1`），提交后的树是 `git status --porcelain` **空**。HEAD 一动正是本件第 20 条里 `p9-claim-count-audit.py` 误报的场景，所以提交后复跑而不是引用改前那份日志：`bash scripts/dev/p9-exit-gate.sh` → **不符判据 0**（`.scratch/p9-exit-gate-5.log`，`CLAIM-rc=0` 且 `MUTANT-rc=1` 反证检查器未空转），`cargo fmt --all -- --check` → **rc=0**。另记：**仓内无 git remote**，`main` 只在本地 ⇒ 不存在「已发布」这一说，与 M9 ≠ 可签名分发同口径。

19. **§3.11 新写的四行让段九两件审计在当前树上退红，但错的是引用格式不是事实**：`p8-line-ref-audit` 报 4 条漂移、`p8-trace-line-audit-strict` 报 2 格不符，逐条回树实测行号全对（`load_jvm_inventory` 确在 `:648`、`GcReport` 确在 `crates/report/src/gc.rs:45`）。根因是两个审计件的解析约定不同：前者按 `` `path.rs:NNN` `` **后跟标识符**取锚点并用 `rglob` 建的**全仓 basename 索引**解析，而 `pages.rs` 在仓里有两份（`crates/app-desktop/src/` 与 `poc/poc-15-egui/src/`）、`gc.rs` 与 `thread.rs` 各有三份，裸 basename 必多义；后者按 `` `Ident` `` **后跟 `` `:NNN` ``**配对，所以 `pages.rs:648` `load_jvm_inventory` / `:673` 这种写法会让每个标识符配对到**下一个**行号。修法是按 §3.9 的房例格式重写：文件给全路径，锚点用「`名称`（`:行号`）」，不写裸 basename——改后 **97 条引用 / 漂移 0** 与 **39 格 / 不符 0**（旧读数 38 格，差额是新增的可校格）。得记的是：**审计件对「怎么引用源码」有隐含语法，新写一张引用表得先照房例，否则事实全对也会退红**。
20. **段七c 在 P9 收口 commit 落盘后误报「陈旧」**（**D-356** 同族复发）：`p9-claim-count-audit.py` 的时效二道证明写成了「被跟踪 **且** HEAD 等于轮内 commit **且** 与轮内 commit 比无差异」，而 `daac955` 一落 HEAD 就不再等于轮内的 `f278bc8`，于是仅在 17:00 被 touch 过、内容一字未变的 `crates/kernel/tests/bench_types.rs` 被读成「内容真变了」。叠 `same_head` 在轮内跑是对的（防「拿旧轮签新名」），但收口后它把**已入库的同一棵树**也拦住了——而 `git diff --quiet <轮内 commit>` 本身就是内容对比，多一道 HEAD 等于把判据又退回「看位相不看内容」。修后真树 **rc=0** 且两文件均判 `[良性]`；**反证**：往该文件追加一行注释 → **rc=1 且具名该文件**，复原后逐字节 sha256 相同（`ea903319787aada8`）⇒ 新判据既不误放也不误杀。

## 6. 证据索引

| 证据 | 路径 |
|---|---|
| 唯一权威门禁轮（43 步） | `docs/reports/evidence/20261208T083843Z/`（43 份逐 step log + `summary.txt` + `index.md`）：**34 PASS + 9 PASS(CONDITIONAL) + 0 FAIL + 0 SKIPPED**、`结论=PASS`、`证据时效=FRESH`、`src_digest=edf20faad9142fb1`——逐行读数见 §1 首行 |
| 两个作废轮（逐条给因，不得静默丢弃） | `ABORTED-20261208T075115Z`（**01-fmt + 04-test 判红**，D-349 计数漂移与 fmt 漏跑；目录内 `01-fmt.log` 的 11 处 `Diff in` 与 `04-test.log` 的 `targets.len()` panic 原文保留）· `ABORTED-20261208T081125Z`（**41 步无收尾行**，D-352 收尾陷阱；`34-release-smoke=PASS` 之后宕掉）· 本轮之前的 `20261207T085349Z`（Stage 0 的 40 步轮，用作 Stage 0 出口自证，**不作 M9 权威**） |
| 入口判定 | `docs/reports/JPA-P9-入口门禁判定与合规偏差.md`（O1~O10 + C1~C10 + D-305~**358** + PD-104~**124** + R-83~88；§22 是 Stage 9 全量登记，§22.1~**§22.8** 逐件，其中 §22.7 是 M9 结论、§22.8 是编号池终登记） |
| POC-16 三件 | `poc/reports/POC-16-实验报告.md`（原型臂 + 正式臂 + 判定表）· `poc/poc-16-cli-skill/{fixtures,frozen-manifests.sha256}` · 正式臂用例 `app-cli/tests/poc16_formal_arm.rs` **5** 例 + `app-desktop/tests/poc16_formal_arm.rs` **4** 例 |
| 目标平台矩阵 | `docs/reports/JPA-P9-目标平台矩阵与跨平台缺口.md` + `scripts/release/build-matrix.sh`（干跑产预期制品与缺口） |
| 发布工程 | `scripts/release/{make-app-bundle.sh,make-dmg.sh,make-offline-package.sh}` · `docs/release/{UPGRADE.md,MIGRATION-V2-to-V3.md,ROLLBACK.md}` · `crates/application/src/upgrade.rs` **19** 例 · `crates/storage/tests/migration.rs` **7** 例（v0/v1/v2→v3 三臂 + 回滚） |
| 追溯矩阵 / 台账 / 风险 | `docs/reports/JPA-P0-003-追溯矩阵.md` **§3.10**（13 WP 行，7 列；当前树另有 **§3.11** 补账节，14 行对应台账 111~124）· `docs/reports/JPA-P1-工作包台账.csv`（P9 轮定稿 **110 行 = 表头 1 + 数据 109**；**当前树 124 行 = 表头 1 + 数据 123**，14 行按 append-only 追加到文件末尾故 WP-P9 十三行仍住 `:98~110` 且全 ACCEPTED）· `docs/reports/JPA-P0-技术风险登记表.md`（主表 **87** 数据行 = 变更节前 89 条竖线行减表头与分隔行；R-83~R-88 六行落在 91~96 行已落主表；变更记录 **30** 数据行 = 该节 32 条竖线行减表头与分隔行） |
| ADR | `docs/adr/JPA-ADR-010-Agent确定性规划与Skill双格式同源.md`（九要素） |
| 出口门复算 | `scripts/dev/p9-exit-gate.sh`（十段 + 七b 具名用例存在性 + 七c 声称例数复算 + 七d 正文夹空格复扫；全部与 cwd 无关，D-304 纪律）· **计划 §Stage 9 收口件要求的「沿用 `scripts/dev/` 六件审计」逐字对应**：P8 那六件 = `p8-claim-count-audit.py`、`p8-decomposition-audit.py`、`p8-line-ref-audit.py`、`p8-trace-line-audit-strict.py`、`md-table-check.py`、`p8-exit-gate.sh`，其中**前五件被 P9 出口门直接调用**，第六件 `p8-exit-gate.sh` 是 P8 自己的门（不递归调用；它的判据由 P9 出口门段一~段八等价覆盖并抬高为断言）。P9 增量三件 = `p9-case-name-audit.py`、`p9-claim-count-audit.py`、`shell-var-swallow.py` ⇒ 出口门实际引用 **8 件**（计划口径的「六件 + P9 增量项」）。常驻检查器 = `scripts/dev/{shell-var-swallow.py,p9-case-name-audit.py,p9-claim-count-audit.py,md-table-check.py}`（七c 现为 **LOG 22 格 + TREE 15 格 + 求和 2 组 + 总数互校**；段九起五件审计的 rc **参与聚合**，不再只打印 ⇒ **D-358**）· 一次性驱动件（**不入库**）`.scratch/append-p9-ledger.py`、`.scratch/probe-gate-34.sh`、`.scratch/probe-claim/`（逐包归集 `pkg-attr.py`） |

## 7. 纪律偏差（代表性；PD-104~**PD-124** 全量住入口文档 §6 与各 Stage 节）

| # | 纪律偏差 | 教训 |
|---|---|---|
| **PD-107** | 口径缺陷对「自洽测试全绿」是隐形的：STW 双计与「算不出/无 GC」不分都能在全绿下长期存在 | 口径类断言必须配**外部锚点**（对齐 POC-11 冻结值），不能只断言自洽 |
| **PD-110** | 入口文档 §7「可复算命令」三条原缺陷（相对路径、本机无 `rg`、`cd` 把目录带走） | 可复算块每条必须**当场贴跑**并核对「有输出 + 输出可解释」；工具可用性也是前提 |
| **PD-115** | O9 fail-open 形只写在文档里、代码里 `risk_level` 仍是自由文本 | 安全裁定要有类型化落点，否则「有守护用例」也只是词表用例 |
| **PD-116** | 抽函数体 `eval` 的驱动件会丢源脚本前置（shebang / `set` / `LC_ALL`），驱动环境 ≠ 权威环境 | 反证驱动必须**抽真件的前 N 行**而非抄函数体；本轮 `.scratch/probe-gate-34.sh` 即此式，且 harness 要落在能还原 `ROOT` 的目录深度上（否则 `src_digest` 对空集求哈希也算「跑通」） |
| **PD-117** | 交付文档引用的 `.scratch` 件与仓内制品名没有和引用一起验（D-344 同类复现） | 出口门加「交付文档引用的 `.scratch` 件清点」段；制品名一律取仓内可执行真名 |
| **PD-118** | 把 60+ 分钟的权威轮当第一道 fmt/test 检查器用，连废两轮 | 起轮前的最小前置 = 本轮改动面定向回归 + 全仓 `cargo fmt --all -- --check` + 受影响包 clippy；判据：出现「结论=FAIL 的归档且红在 01/04 这类最早期步骤」即为违反现场 |
| **PD-119** | 文档里的「N 例」用 `grep -c '#[test]'` 得出，而本仓 10 个文件的该字面出现在注释/字符串里、子目录还会漏 | 例数一律取权威轮逐包聚合为真值、模块级用「紧邻 `fn` 配对 + 递归」细分，且**必须回求和互校**；已固化为 `p9-claim-count-audit.py` 并接入出口门 |
| **PD-120** | 「自动取最新归档」的复算件在新一轮在跑时会静默回退到上一轮，把「没跑到」报成「不符」 | 自动选档必须带**双闸**：归档有收尾行（轮跑完）+ 归档不早于仓内代码（定性走内容侧，见 **PD-123**）；不达即报「陈旧/未完成」而不是抛 22 条伪缺陷 |
| **PD-121** | 刚写进纪律的禁令在同一个 `scripts/dev/` 目录里还留着一条（出口门段七曾用 `grep -c '#[test]'`） | 纪律落成常驻件时要把 `scripts/dev/` 本身当被审对象扫一遍；本清单 §5.1 第 6/7 条同理（表格单元写字面竖线、引用缺陷原文时自带缺陷形） |
| **PD-122** | 交互 shell 是 zsh，`${PIPESTATUS[0]}` 恒空 ⇒ 「rc=」看起来没报错，实际是取不到 | 任何取管道首段 rc 的复核一律包进 bash 再取（zsh 侧是 1 基小写 `pipestatus`）；反证两臂的 rc 均以此法录得 |
| **PD-123** | 拿 mtime 当新鲜度判据，而权威轮自己的 `13-baseline` 步会 `touch` 一个源件（**D-356**）——判据在正确的事实上报错，还附一句「必须重跑」诱导起新轮 | 新鲜度一律回内容侧（哈希或 `git diff`），mtime 只配做粗筛；新判据落盘前先跑一遍「**权威轮自己会不会触发它**」，会触发就不是测试在报缺陷，而是判据在报自己 |
| **PD-124** | 跨轮拿当前树回头判上一轮的声称（**D-357**），以及判据件只打印 rc 不聚合退码（**D-358**）——两者都是「最后一道门」自己变成假绿源 | 两条铁纪：① 历史声称钉**那一轮的树**复算（锚 commit，不覆写旧文档的数）；② 任何判据站点都要过一遍「这条断言为假时它会退红吗」，并把子件 rc 聚合到整件退码 |

## 8. 本轮没有做、不得被读成已做的事

1. **没有签名与公证**：`.app`/`.dmg` 是 adhoc（arm64 链接器强制性签名），`codesign`/`notarize` 面判 `UNSUPPORTED`；不得写「已签名可分发」（R-85）。
2. **没有 Windows/Linux 真机验证**：跨平台只到「预期制品清单可复算」（C8/R-84）；`ci.yml` 的三 OS 矩阵是**已配置未在本轮取结果**。
3. **没有自然语言入口**：O3 明确不做，`JPA-00-005 §8.6` 第 1 条判**不满足**（D-314）；Agent 页展示的是结构化计划与会话，不是对话。
4. **没有把 A1 变绿**：诊断类 Skill 只是把 P8 的六态与限制披露原样透传（O6），Precision/Recall/Top-1/Traceability 四项仍是 P8 的判红值。
5. **没有异步 Agent 运行时**：19 能力/10 Skill 的执行链是同步的，不进 `jpa-task` 调度器；`batch run` 是前台语义。
6. **没有 Desktop 性能画像与真人点击验收**：12 页只有功能面离屏证据（R-86 性能面保留开放）。
7. **没有新的 fuzz 基线文档**：九目标基线读数的唯一落盘处是入口文档 **§22.1/§22.2**（表 + 三条口径 + 注入反证），本轮**不再单开** `P9-Fuzz-基线.md`——P8 那份文档的 §9「残留观察项」仍然有效，其中第 5 条（第 9 目标待立项）已由 C7 闭环。
8. **没有 commit**：本轮全部改动按 P8 既定提交节奏随收口 commit 落盘（PD-87 裁定：单轮全量、以权威轮为准），截至本清单定稿工作树未提交。
