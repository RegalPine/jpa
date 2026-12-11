# JPA-P8 首轮交付物清单

P8 = 性能异常与根因分析。本清单是「P8 对外交付了什么、以什么口径、哪里没做」的**唯一落盘处**；易变数（crate 计数、测试四式、digest、批次号）只在本节存权威值，其余文档只引不存。结构逐节沿用 `JPA-P7-首轮交付物清单`（§0~§8）。判定纪律：evidence-grade——每个数字实测、每个偏差登记、每道门 rc 有出处、**A1 判红不得被门禁绿洗成指标达标**。与 P7 最大的差别是本轮**头条判定是负面的**：POC-17 正式臂的 Precision 0.667 / Recall 0.462 / Top-1 0.143 全部未达 A1（⇒ §3 / §4.1），本清单不为此调整口径。

## 0. 已裁定口径（详见入口文档 §0 / §0.3）

| # | 口径 | 一句话 |
|---|---|---|
| **O1** | 版本与可见性冻结（第五次沿用） | `[workspace.package] version` 保持 **`0.5.0`**；`nav.rs` 的 `View` 仍 `{Overview, Tasks, Settings}`，Anomaly / Root Cause 面保持 `Reserved`（⇒ D-91 / R-55） |
| **O2** | WP-P8-012 不做 UI | 交付**库能力 + CLI + 报告两节** + `visualization` 侧证据图谱/假设比较的**数据模型与纯函数**，无 egui Widget（⇒ **D-266 / D-277**）；**永远不得因「有 CLI」写成 UI 已交付** |
| **O3** | POC-17 双阶段 CONDITIONAL | Stage 0 建场景集 + 真值表 + 原型臂基线判 `PASS(CONDITIONAL)`；Stage 9 用正式引擎复跑**同一冻结数据集**（`JPA-04-012 §11.5` 不得回改、阈值先定后测 R-77） |
| **O4** | 零新增外部依赖 | 不引 `statrs`/`ndarray`/`petgraph`/`rand`；稳健统计、变化点、因果图遍历全部自研并逐个给真值单测 |
| **O5** | 纯离线优先 + 零新增高风险动作 | 取数走既有 `jpa-query` + `data-access`，不建第二套序列模型；根因侧「补充采集建议」只出**待授权计划对象**，执行回 `diagnostics` 八要素闸门（引擎自身 `the_engine_can_never_execute_a_plan_it_produced`） |
| **O6** | 算法深度取 V1.0 字面清单 | V1.1+ 一律显式 `Unsupported` + 单测钉计数：季节性基线、多变量统计、在线增量、贝叶斯评估、历史案例检索、跨服务聚合、自动部署事件关联（⇒ **D-262**） |
| **O7** | 不建第二套事实三处硬约束 | 结论态唯一词表出处（C1）/ 异常结果落 `domain` 两 crate 无互依赖（C2）/ 指纹是既有结构的确定性投影（C3），各配一条「建成第二套就判红」守护 |
| **C1~C9** | 计划与规范冲突九条 | 逐条住入口文档 §0.3；后果件是 **`JPA-ADR-009`**（C1 两态映射表 + C3 参与字段清单）与 **D-256 / D-257 / D-260 / D-262 / D-263 / D-264 / D-266 / D-273** |

## 1. 交付基线（易变数唯一权威）

| 项 | 值 | 证据 |
|---|---|---|
| **唯一权威门禁轮** | `docs/reports/evidence/20261207T050530Z/`：`scripts/quality-gate.sh --offline --fuzz --baseline --fuzz-seconds 120`，**40 步 = 31 PASS + 9 PASS(CONDITIONAL) + 0 FAIL + 0 SKIPPED**（PD-96 判据复算：`grep -cE '^[0-9]{2}[a-z]?-[a-z0-9-]+=' summary.txt` → **40**；`grep -cE '=(FAIL\|SKIPPED\|DEFERRED\|ERROR)'` → **0**；`summary.txt` 只有 `src_digest=827f62a20e81e405` 一行、**无** `src_digest_end=` ⇒ 起末相同 → **`证据时效=FRESH`、`结论=PASS`**；时效三行 `latest_code_mtime=1796619776` / `archive_started=1796619931` / `src_digest=827f62a20e81e405`） | 该轮 `summary.txt` + `index.md` + 逐 step log |
| **被弃轮（逐条给因，不得静默丢弃）** | `20261205T163616Z`（`target/` 事故 **PD-95**，`13-baseline=FAIL`）、`20261205T174327Z`（同机受扰 **PD-96**，四处 SIGKILL/SIGTERM）、`20261207T025313Z`（**3 步**，PD-96 纪律确立后的首次空载重跑，被下一条取代）、`20261207T025758Z`（**38 步 + `13-baseline=FAIL`**：缺 `15-redact-scan`/`20-fuzz-smoke` 两行 ⇒ 轮被中断；且该轮 bench 跑在 **D-289** 修复之前，threshold ×25.1 判红是**旧实现的真签名**）、`20261207T035025Z`（**3 步**，轮内决定补 §24.5 五项缺口 **D-291** 需改 `src/` ⇒ 主动作废重跑）、**`20261207T040310Z`**（**40 步但 `20-fuzz-smoke=FAIL(rc=1)`**：`parse_gc_log` 真崩一条 ⇒ 按 **D-292** 修 `crates/*/src/*.rs` 后 `src_digest` 起末不再相同，该轮不得作权威；其 fuzz 现场与日志仍作 **PD-94/D-293** 的失败分支取证件保留） | 各目录 `summary.txt` 行数与 `13-baseline.log` 尾段（`grep -c '×3 采样'` 在 025758Z 为 **0**，可复核该轮未含 D-289 修复；040310Z 的 `20-fuzz-smoke.log` 里 `本轮新增崩溃现场` 一行在，本权威轮的没有） |
| 门禁轮 Git 状态 | HEAD = **`42c18b8`**（main，P7 收口 commit）；起轮时刻工作树 **564 项未提交**（P8 全阶段增量），随本收尾 commit 落盘（PD-87 裁定的提交节奏：P8 单轮全量，不做阶段性 commit 以权威轮为准）。**本轮 index 被清空一事见 §5 D-294**：同一工作树在门禁后测得 `git status --porcelain -uall` = **944 行 / 已暂存 0 条**，两个口径都登记，不以任何一边覆盖另一边 | 同轮 `summary.txt`「Git 提交」「工作树状态」两行 |
| 工具链 | rustc **1.99.1** (58cf8f9c3) / cargo 1.99.1 / clippy 0.1.99，全程 `--offline` | 同轮 `summary.txt` 头部 |
| **主机口径（两件事，不得混用）** | 门禁自述 **`Darwin 25.6.0 arm64`**（`uname -r`）；产品版本 `sw_vers -productVersion` = **`26.7.3`** | 同轮「主机」行 vs `sw_vers` |
| **测试总量（交付态）** | 主 workspace **3 799 passed / 149 个测试目标 / 9 ignored / 0 failed**（P7 是 3 493 / 139 / 7 / 0 ⇒ **+306 例 / +10 目标**）；poc workspace **560 passed / 52 个测试目标 / 5 ignored / 0 failed**（P7 是 517 / 49 / 5 / 0 ⇒ **+43 例 / +3 目标**） | 同轮 `04-test.log` / `08-poc-test.log` 按 §1.2 四式 |
| **逐 crate 归集（P8 增量）** | 新 crate lib：`jpa_analysis_anomaly` **45**（detectors 8 + domains 8 + baseline 7 + pipeline 7 + model 5 + normalizer 5 + quality 3 + error 2）、`jpa_analysis_root_cause` **102**（ranking 19 + api 22 + conclusion 13 + evidence 11 + causal 10 + hypothesis 9 + context 8 + verification 8 + error 2）；集成新目标：`bench_detect` **0 passed / 1 ignored**、`bench_engine` **0 / 1 ignored**、`fuzz_seeds` **5**、`app-cli/tests/diagnosis.rs` **16**、`visualization/tests/p8_views.rs` **4**、`parser-gc-log/tests/fuzz_regressions` **7**（**D-292** 修复新建的目标）；既有目标增量：`jpa_domain` 282 → **317**（P8 本体 = anomaly 12 + fingerprint 12 + root_cause 10 + diagnostic 1，第四项是 `diagnostic.rs` 的 `wp_p8_d119_the_session_record_is_a_projection_not_a_second_state_machine`；加总 **+35** 与 282 → 317 自洽，⇒ 入口文档 **D-300** 第 (4) 类）、`jpa_visualization` 61 → **89**（`evidence/tests.rs` 17 + `compare/tests.rs` 11；两模块本体 `#[test]` 为 0，用例经各自 `mod tests;` 外链）、`jpa_application` 103 → **133**（diagnosis_service 20 + report::anomaly 4 + report::diagnosis 6）、`entity_store` 28 → **42**、`enum_cardinality` 33 → **45**、`migration` 5 → **6**、`architecture_guard` 14 → **15**、`jpa_storage` 199 → **202**、`jpa_collector_core` 84 → **85**、`parser-core/tests/fuzz_regressions` **5 → 7**（D-283 float_roundtrip + D-292 溢出两族；其余 fuzz_regressions 目标 jfr 3 / otel 7 / foreign_format 5 本轮不变） | 同轮 `04-test.log` 按 `Running … deps/<name>-<hash>` 段拆分 |
| **ignored 7 → 9 的构成** | 新增两条**都是基准本体**：`detection_operations_are_measured_and_linearity_is_guarded`、`root_cause_operations_are_measured_and_linearity_is_guarded`（理由串明写「开销基准需要独占 CPU 且必须显式选 profile，不进常规测试轮；由 `scripts/baseline.sh` 的 p8 步调用」）⇒ 由同轮 `13-baseline` 以 `--ignored` 实跑，**不是藏用例** | `grep -E '^test [^ ]+ \.\.\. ignored' 04-test.log` |
| workspace 成员 | **37 个 crate**（P7 的 35 + **`analysis-anomaly`** / **`analysis-root-cause`**）；`Cargo.lock` 全部 `jpa-*` 包 **`0.5.0`**（无半 bump） | `ls -d crates/*/ \| wc -l`；同轮「主 workspace」行 |
| **模型与存储接线增量（逐条对账计划 §Summary）** | ① crate 35 → **37** ✓；② `EntityMapping` 实现 **28 → 38**（计划预估 35，**实测多 3**：`diagnosis.rs` 9 条 + `session.rs` 1 条 D-119 + `diagnostic.rs` 1 条等，逐条见 `grep -c 'impl EntityMapping for '`）✓ 超额；③ `DOMAIN_TABLES` 53 → **59**、`ALL_TABLES` 64 → **70**（`migration.rs:125/1311/1551` 两处 pinned assert 同步）✓；④ `SUPPORTED_SCHEMA_VERSION` 1 → **2** + `apply_v2` 存在且 v1 旧库升级实测（C4/D-257）✓；⑤ fuzz 目标 7 → **8**（新增 `detect_anomaly`，首个跨出 parser 层）✓；⑥ 门禁步 37 → **40**（`31-poc-17` / `31b-poc-17-selftest` / `32-diagnosis-eval`）✓；⑦ 追溯矩阵新开 **§3.9** ✓；⑧ 台账 85 → **97 行 / 96 条数据行**（WP-P8 十二行，本轮已逐行转 **ACCEPTED**，上限 CONDITIONAL）✓ | `grep -n 'TableSpec; 59\|ALL_TABLES, 70' crates/storage/src/sqlite/migration.rs`；`grep -c 'impl EntityMapping for ' crates/data-access/src/entity_store*.rs crates/data-access/src/entity_store/*.rs` |
| poc 成员 | **17 个**（`members` 数组 **16** 条 + `poc-18-cross-platform` 直跑不进 members；两口径**同时**写，见入口文档 **PD-86**）；本轮新增 **`poc-17-diagnosis`** 已入 `members`，故 `06/07/08` 三臂覆盖它 | `grep -n 'members' -A 18 poc/Cargo.toml`；同轮「poc 成员」行 |
| **体积（可复算，双口径）** | **两个口径必须同时读，任一单独使用都会失真（⇒ §5 **D-294**）**：① tracked diff `git diff --numstat -M 42c18b8 -- crates fuzz tests poc` = **71 个文件 / +6 852 / −2 546**（其中 `.rs` 23 个文件 +4 170 / −100）；② 未跟踪件 `git ls-files --others --exclude-standard -- crates fuzz tests poc` = **283 个文件**（`.rs` 49 个 / 非 `.rs` 234 个）。合并后：**`.rs` 合计新增 39 657 行**（`*/src/*.rs` **32 822**、`*/tests/*.rs` **5 475**、余 **1 360** 为 `examples/` + `build.rs` + `fuzz/fuzz_targets/*.rs`）、**非 `.rs` 新增 151 439 行**（fuzz 语料 175 条 + `README.txt` + poc 夹具 + `Cargo.toml`/`Cargo.lock`）、删除 **2 546** 行。**为什么旧读数作废**：本轮 index 被清空（D-294），P8 新建的 283 个文件全部落到 `??`，单跑 ① 会得出「+6 852」这种把整个 P8 新增面漏掉的数；本行原先写的「`.rs` +39 278 / 5 个未跟踪新件」是 index 尚在时的口径，现已不可复现，按 ①+② 双式重算取代 | `.scratch/p8-size.py`（①②合并分类）+ `git status --porcelain -uall` = **944 行** |
| **fuzz 基线** | **八目标**（新增 `detect_anomaly`）各实跑 ≥120 s 全 rc=0 / `deadly=0` / `unrecognized=0`；基线 **1 028 288** 次（逐目标读数与八段求和互校住基线文档 §4）；`artifacts` 差集 **0**；第 8 目标受控注入反证 rc=1 + `deadly signal` + 现场已清 + **双 sha256 补丁往返**证明回滚是字节级还原（原「回滚 diff 0 行」因该文件未跟踪而是空证据 ⇒ **D-294**）；语料 **175 条 / 2 412 198 B**（detect_anomaly 25 条，洁净度改用与 index 无关的 `find` + 字节和双测）。**本权威轮零新崩溃；P8 阶段累计 1 条且已闭环**（`parse_gc_log` 的 `attempt to add with overflow` ⇒ **D-292**，修复带回归用例 7 条） | `docs/reports/fuzz/P8-Fuzz-基线.md` §0/§4/§5/§6/§7（`fuzz/sessions/` 不入库） |
| **性能基线** | `13-baseline` 的 p8 三臂：检测侧 **22** 行（批次 `1796620997309`）+ 根因侧 **12** 行（批次 `1796621009010`）+ 两臂进程级墙钟（3 行，`2026-12-07T05:23:31Z/32Z`）；D-289 修复后 threshold 量级余量 **@1k ×5.9 / @10k ×5.0**（线性度守卫实测 **×11.6** ≤ 上界 ×15.0——被弃轮 `20261207T025758Z` 曾在此判红 ×25.1）、`[contention]` 采样离散 < 2× ⇒ 本轮独占 CPU 成立 | `docs/reports/baseline/P8-检测开销画像.md` §2/§3/§4/§5（raw 件 `docs/reports/baseline/raw/20261207T052023Z/`） |
| **轮次副作用件（随收尾 commit 入库）** | 门禁整轮覆写 `poc/reports/data/` 的 POC-02/04/05/06/07/08/10/11/15 console 与 JSON；`13-baseline` 追加 `docs/reports/baseline/{build-time,cli-latency,kernel-types,p8-detect,p8-root-cause,p8-arm-e2e}.csv` 本轮快照行（现状：`p8-detect.csv` **88 行 = 4 批 × 22**、`p8-root-cause.csv` **48 行 = 4 批 × 12**、`p8-arm-e2e.csv` **18 行 = 6 组**）；`docs/reports/evidence/index.md` 追加本归档条目。**已知污染两批**：`p8-detect.csv` 含轮外手工批次 `1796616113826`（2026-12-07T04:01:53Z，⇒ **PD-97**），以及作废轮 `20261207T040310Z` 的 `1796617005332` / `1796617017051`（raw `20261207T041438Z`）——**一律不删数据、不入任何表**，权威轮只认 `1796620997309` / `1796621009010` | `git status --porcelain`；同轮 `13-baseline.log` 尾段 + `docs/reports/baseline/raw/20261207T052023Z/` |

### 1.1 版本口径裁定（本节是「P8 对外是什么版本」的唯一出处）

**裁定：本轮不 bump、不宣布。`[workspace.package] version` 保持 `0.5.0`（`Cargo.toml` 即证据）。导航不翻转（O1）。** 与 P4~P7 裁定同构，但本轮多一条负面判据：P8 的算法门槛 **A1 未达**（§3），即便版本号可用也不具备「宣布 1.5.0」的评测前提。**解锁条件（唯一）**：M3 收口轮宣布 1.0.0 后 P8 能力随版本发布且**同轮** nav 翻转；「版本 bump」与「导航翻转」不得只做一个（⇒ **D-91 / R-55** 族）。

### 1.2 计数口径（固定四式，逐字沿用 P3~P7 §1.2）

```bash
LOG=docs/reports/evidence/20261207T050530Z/04-test.log
grep -cE '^test [^ ].* ok$' "$LOG"                       # passed   → 3 799
grep -cE '^test [^ ].* FAILED$' "$LOG"                   # failed   → 0
grep -c '^test result: ok' "$LOG"                        # 测试目标 → 149
awk '/^test result: ok\./{s+=$8} END{print s+0}' "$LOG"  # ignored  → 9
```

**汇总行判据必须用 `^test result: ok\.`**（不是 `^test result:`）：后者会误命中 `test result::...` 一类**模块内单测名行**（P7 轮实测 27 条，本轮同族仍存在）。poc workspace 同四式跑 `08-poc-test.log`。`awk` 取 `$8` 是 ignored（`$4` passed、`$6` failed）。**逐 crate 归集不用 shell 管道**：`Running` 行的包名在括号内的 `<name>-<hash>` 段，须按 `(?:Running|Doc-tests) … (…deps/<name>-<hash>)` 取末段再 `rsplit('-',1)`（`.scratch/p8-targets.py` 即此式，本轮 149 段全解出、passed 求和恰等四式的 3 799 —— 两个独立口径互校）。

## 2. 工作包一览（12 / 12 ACCEPTED（含 CONDITIONAL 上限），官方名取 `JPA-09-002 §13`；台账 `docs/reports/JPA-P1-工作包台账.csv:86~97`）

| WP | 交付物与验收锚点 |
|---|---|
| WP-P8-001 环境指纹 | `jpa_domain::fingerprint` **12** 例：`the_participating_field_list_is_the_recipe_contract`（参与字段清单即契约）、`a_misspelled_dimension_cannot_silently_enter_the_hash`、`an_empty_jdk_version_is_unknown_and_not_zero`、`the_annotation_fields_never_participate_in_the_hash`、`diff_reports_which_field_diverges_instead_of_a_bare_boolean`；投影是既有 `domain::environment` 结构的纯函数（C3），落 `performance_baseline` 的列而非新表 ⇒ **CONDITIONAL**（容器与 JDK 11/17/25 臂不可得 ⇒ R-81） |
| WP-P8-002 工作负载指纹 | 同上 `fingerprint` 内 `the_workload_class_lexicon_is_the_six_section_63_labels` + `unknown_workload_dimension_is_never_treated_as_equal`；四类画像各指到实测来源，负载描述只到「注入器自述」级 ⇒ **CONDITIONAL**（无压测工具 ⇒ R-81） |
| WP-P8-003 性能基线管理 | `jpa_analysis_anomaly::baseline` **7** 例（滚动统计 / 隔离 / 冻结 + 两条 `Unsupported` 出口）+ `jpa_domain::anomaly` **12** 例（`a_sparse_baseline_is_stored_but_cannot_bound`、`threshold_provenance_lines_up_field_for_field`）+ `performance_baseline` 落库 ⇒ **CONDITIONAL**（无跨机长跑臂） |
| WP-P8-004 静态阈值检测 | `detectors` **8** 例（threshold / threshold_below 臂）+ `domain::anomaly::ThresholdPolicy` 常量附推导出处（R-77 先定后测）+ `app-cli/tests/diagnosis.rs` 黑盒 ⇒ **CONDITIONAL**（POC-17 A1 Precision/Recall 判红，误报/漏报基线已登记） |
| WP-P8-005 统计异常检测 | `baseline` 7 + `normalizer` **5** + `quality` **3**：中位数 / MAD / 分位数 / IQR 自研（O4 零依赖），逐条真值单测；稳健臂与朴素均值臂同表对比 ⇒ **CONDITIONAL**（统计核无第三方实现作交叉验证） |
| WP-P8-006 趋势与变化点检测 | `detectors` 的 trend / change_point 臂 + `bench_detect` 的 `[linearity]` 守卫；在线增量与周期性预测显式 `Unsupported` 并被计数钉住（O6） ⇒ **CONDITIONAL**（深度边界 D-262，不得因场景名含「趋势」声称覆盖周期性） |
| WP-P8-007 多指标异常关联 | `pipeline` **7** + `domains` **8**（八域臂）：`NOT_COMPARABLE` 是硬门（`not_comparable_blocks_regression_and_latency_verdicts`），跨源时钟域缺映射一律 `INCONCLUSIVE` ⇒ **CONDITIONAL**（R-80 单机无多源 NTP 臂；POC-17 两臂 0 场景命中硬门 ⇒ 该门只在库内用例上被证伪过） |
| WP-P8-008 Evidence Framework | `jpa_analysis_root_cause::evidence` **11** 例（`overlapping_uncertainty_never_produces_an_ordering`、`missing_evidence_text_always_lands_on_a_known_gap_type`）+ `api` 的 `neutral_and_unrecorded_polarities_are_not_counted_as_support` / `the_same_evidence_is_never_counted_twice_across_lists` + 新表 `evidence_relation`（N:N，C4）⇒ **CONDITIONAL**（v1→v2 迁移前的旧库无该表，D-257） |
| WP-P8-009 Causal Candidate Graph | `causal` **10** + `context` **8**：22 条规则全对枚举、不强制唯一根因、并列候选如实输出；自研 BFS/DFS 不引 `petgraph`（O4）⇒ **CONDITIONAL**（POC-17 §7.3 实证 **S08 检出对了却生成 0 条假设** = 规则表结构性缺口，未折进分母但已点名） |
| WP-P8-010 Root Cause Ranking | `ranking` **19** + `conclusion` **13** + `api` **22**：`ranking_is_total_and_ties_break_deterministically`（R-78）、`two_mutually_exclusive_supported_hypotheses_are_a_conflict_not_a_winner`、`an_evidence_gap_caps_the_conclusion`（R-75 负样本不升格）、结论态唯一词表 §16.2（C1 / **D-256**，映射表 `JPA-ADR-009`）⇒ **CONDITIONAL**（A1 Top-1 0.143 判红，正式臂未达强态：`CONFIRMED`/`STRONGLY_SUPPORTED` 在本数据集不可达） |
| WP-P8-011 诊断验证计划 | `verification` **8** 例（`the_engine_can_never_execute_a_plan_it_produced`、`an_aborted_round_never_permits_a_verdict`、`spawning_and_gap_discovery_do_not_move_the_status`）+ `api::every_gap_type_maps_to_a_supported_verification_method` + `gap_driven_method_selection_never_picks_the_most_expensive_first`；产物是待授权计划对象，执行回 `diagnostics` 闸门（O5）⇒ **CONDITIONAL**（无历史案例检索，C8） |
| WP-P8-012 综合诊断报告 | `jpa_visualization` **89** 例中 P8 面 **28**（`evidence` 17 + `compare` 11，逐个 `wp_p8_012_*` 前缀）+ `tests/p8_views.rs` **4** 跨视图用例 + `report::anomaly` **4** / `report::diagnosis` **6**（两条强制免责段前置、JSON 与 Markdown 同源）+ `diagnosis_service` **20** 编排 + CLI **七条新命令 + 两条报告出口**（`jpa anomaly detect\|baseline\|explain`、`jpa root-cause analyze\|rank\|verify-plan\|relate`、`jpa report anomaly\|diagnosis`）⇒ **CONDITIONAL**（**O2 上限**：无 egui Widget、nav 未翻转；**D-290** 边-关系映射表规范缺失；**D-291** §24.5 五项认识论地位初稿只建三项，本轮补齐） |

跨包件：`architecture_guard` 14 → **15**（两个新 crate 追加进 `analysis` 遍历数组，否则 C2 规则在 P8 空转）+ `enum_cardinality` 33 → **45**（P8 新枚举逐个登记基数）+ `migration` 5 → **6**（v1→v2 升级实测臂）+ 新建 **`JPA-ADR-009`**（C1 两态映射表 + C3 参与字段清单）。全阶段 `wp_p8_*` 命名用例 **60** 个 `fn`（`.scratch/wp8-fns.txt` 逐字可核，唯一数 = 总次数），其中 **55** 条走 `wp_p8_NNN_` 编号（001 2 / 003 1 / 004 3 / 006 1 / 007 2 / 008 5 / 010 5 / 011 3 / 012 33）、另 **5** 条按锚点命名而非编号（`wp_p8_d119_*` 三条 + `wp_p8_the_nine_diagnosis_mappings_agree_with_the_table_catalog` + `wp_p8_a_seventeen_digit_real_survives_the_readback_drift_check`）；编号桶 012 的 33 条里 28 条在 `jpa_visualization`（`evidence/tests.rs` 17 + `compare/tests.rs` 11）、5 条在 `crates/analysis-anomaly/tests/fuzz_seeds.rs`。其余用例按模块语义命名。

## 3. PoC 与裁定（O3 的 CONDITIONAL 执行面）

| PoC | 判定 | 依据 |
|---|---|---|
| **POC-17**（异常检测与根因评测，两臂同一冻结数据集） | 入口判定 `PASS(CONDITIONAL)`（C5 裁定 + 入口 §3 表；门禁 `31-poc-17=PASS` 只判数据集可复现）+ 综合判定 **FAIL（A1 未达）/ 评测面成立**（门禁 `32-diagnosis-eval=PASS(CONDITIONAL)`） | 原型臂全片 11 场 P 0.391 / R 0.474；评测分片 7 场两臂差分 P **0.429 → 0.667**、误检 **8 → 3**（−62.5%）、R **0.462 → 0.462（一动没动）**、**Top-1 0.571 → 0.143（退化）**、置信校准 0.700 → 0.350、可回溯 1.000 → 0.800。**A1 四项判红如实登记，未调阈值凑分**（R-77） |
| **POC-17 构造面反证** | `31b-poc-17-selftest` = ****PASS**** | 不读盘、CI 无 JDK 也能跑：注入假指纹/假指标证明判定式非空跑；把归档 §7.1 的 Precision 改掉必判红（POC-17 报告 §10 反证段） |
| **门禁步反证** | `31` 用改指纹末位、`32` 用改 §7.1 数字各注入一次，**均实测退 1 且给出可读原因**，复原后回 0/2 | **PD-94** 新纪律：带判定分支的脚本，其失败分支必须至少跑过一次（`quality-gate.sh` 曾从未走过判红分支） |
| POC-01/02/06/07/08 | 沿用既有判定，本轮整轮重跑 | `--baseline` 使 `13-baseline` **PASS**（p8 三臂本轮落盘）；`14-console-sync` **PASS** 表明原始件与报告口径同步 |
| POC-05/10/12/13/14/18 侧 | **PASS(CONDITIONAL) 沿用** | `21/21b/22/22b/25/27/28/29/30` 本轮复跑，rc 与限制披露不变；`30-live-smoke` 无 JDK 即 DEFERRED 的口径由 `30-live-smoke=PASS(CONDITIONAL)` 承接 |
| **POC-16** | **未执行**（`poc/` 无 `poc-16-*`） | `JPA-09-004 §24.5` 要求进 P8 前完成 POC-16 + POC-17，实测只有 POC-17 ⇒ 入口文档 **D-260** 只裁到 POC-17 双阶段，**POC-16 继续挂账**（§8 第 6 条），不得读成「已并入 POC-17」 |
| ADR | **新建 `JPA-ADR-009-根因结论词表与指纹投影口径.md`** | C1 两态映射表（`JPA-09-005` 六态 ↔ `JPA-04-012 §16.2` 六态 + `REJECTED` 归假设态）与 C3 参与字段清单是本轮唯一跨系统选型落盘 |

## 4. M8 出口条件判定表（对照 `JPA-09-005 §4.9` DoD 与计划 §Summary）

| 出口条件（原文要点） | 判定 | 证据 |
|---|---|---|
| 典型 CPU / 内存 / GC / 线程 / 锁 / 调用链异常生成**可解释**诊断，附支持证据、反证与验证计划 | **满足（库能力 + CLI + 报告节，全部 CONDITIONAL）** | `domains` 八域臂 + `report::diagnosis` 6 例（证据台账与闸门同页打印）+ `verification` 8 例；§2 十二行 ACCEPTED；台账 `:86~97` |
| **负样本不误报确定性根因** | **满足（限定：库内用例 + 原型臂 S11）** | `a_hypothesis_with_no_evidence_and_no_data_is_inconclusive_not_contradicted` + `an_evidence_gap_caps_the_conclusion`；S11 结论态 `INCONCLUSIVE`（未出确定性根因，但产生 2 条误报异常 ⇒ 该条 DoD 只判「不误报确定性根因」这一半）。**注**：S11 属 CALIBRATION 分片，正式臂按 R-77 过滤未跑，故此判定的臂是原型臂 + 库内用例 |
| 全部结论可追溯原始证据 | **部分满足（正面 0.800~1.000，负面是强态不可达）** | 原型臂 Traceability 1.000 (11/11) PASS；正式臂评测分片 0.800 (4/5) **FAIL**（S05 有意不接证据臂）；`evidence.rs` 的图谱层把 `NOT_RECORDED` 单列（D-291） |
| POC-17 十一场景评测报告（Precision / Recall / Top-K / Confidence Calibration） | **满足（报告出全 + 数字判红如实）** | `POC-17-实验报告.md` §6/§7 十三项指标 + 逐场景明细 + 结构性缺口披露；`32-diagnosis-eval` 使报告数字与库内事实可复跑对账 |
| 门禁 `--offline --fuzz --baseline` 全绿 40 步 | **满足**（`20261207T050530Z`：**31 PASS + 9 PASS(CONDITIONAL) + 0 FAIL + 0 SKIPPED**，PD-96 判据全过且 `证据时效=FRESH`） | §1 权威门禁轮（PD-96 三判据 + `15-redact-scan` + `20-fuzz-smoke` 齐备） |
| fuzz 第 8 目标 + 语料 + 基线文档 | **满足** | `P8-Fuzz-基线.md`；`FUZZ_TARGETS` 八名集合相等进门禁；零新崩溃 + 注入反证预言机有效 |
| 存储 v1→v2 迁移闭环（6 表 / 4 处加列） | **满足** | `SUPPORTED_SCHEMA_VERSION` 1 → 2、`apply_v2`、`migration` 6 例、`EntityMapping` 38 |
| 「不建第二套事实」三处硬约束（C1/C2/C3） | **满足** | ADR-009 唯一词表 + `architecture_guard` 15 + fingerprint 12 例（每条都有「建成第二套就判红」反证） |
| desktop Anomaly / Root Cause 页与统一工作区 | **不适用** | O1/O2 冻结（⇒ D-91/D-266），属产品可见性轮 |
| A1 精度门槛达标（`JPA-08-005 §17.3`） | **未满足（判红已登记）** | §3；**不得被门禁绿洗**，是 M8 结论取 PASS_WITH_LIMITATIONS 的直接原因 |
| 版本 1.5.0 / M8 发布 | **不适用** | §1.1 裁定：P8 记为 0.5.0 之上的分析增量，且 A1 未达不构成发布前提 |

### 4.1 M8 结论

**PASS_WITH_LIMITATIONS（版本停 `0.5.0`，不对外发布，且算法精度门槛未达）**。判据：12 工作包 ACCEPTED（含 CONDITIONAL 上限）、40 步权威门禁 PASS 且 FRESH、八目标 fuzz 零新崩溃 + 第 8 目标注入反证预言机有效、D-119（P7 明文挂 P8 的唯一技术欠账）真正闭环、C1~C9 九条冲突全部 Stage 0 落盘无临场猜。限制：(1) **A1 四项判红**（Precision 0.667 / Recall 0.462 / Top-1 0.143 / Traceability 0.800），其中 Top-K 退化是本轮最重要的负面发现，根因是数据集无第二时间窗与变更事件源、非引擎回归（POC-17 §7.2 第 3 条）；(2) 交付面是**库能力 + CLI/headless + 无 UI**（O2，D-266/D-277）；(3) 一切评测只在**本机单台 arm64 + 冻结数据集**，缺 JDK 11/17/25 与容器臂（R-81）；(4) V1.1+ 七项显式 `Unsupported`（O6/D-262）；(5) 性能列是本机口径的单次代价画像，不外推生产可用性（画像 §抬头三句）；(6) `p8-detect.csv` 混入一批轮外手工采集（**PD-97**，已披露不入表）。**M8 ≠ 1.5.0 发布**；完整语义须等 M3 收口轮宣布 1.0.0 并翻导航后才可主张。

### 4.2 未达成项（属下一轮，不得被读成本轮已完成）

1. **A1 精度门槛**——需要新增信号槽（`ALLOCATION_RATE` / `THREAD_POOL_SATURATION` / `THROUGHPUT_DROP` 三类结构性缺口）与第二时间窗数据集，**不是重跑或调阈值可得**（R-77 先定后测已封死调参路）。
2. **`CONFIRMED` / `STRONGLY_SUPPORTED` 强态不可达**——数据集性质（无变更事件源、无第二窗），须在下一轮引入含部署事件的场景集。
3. **Desktop 两页与 nav 翻转**——随 M3 收口轮（⇒ D-91/D-266/R-55）。
4. **在线增量检测 / 季节性基线 / 贝叶斯评估 / 历史案例检索 / 跨服务聚合 / 自动部署关联 / 多变量统计**——O6 显式 `Unsupported` 并有计数守护（不是漏做，是本轮不做）。
5. **`analysis-root-cause` 未建 fuzz 目标**（目标数停 8）：外部导入的根因结论 JSON 才是真不可信面，下一轮补第 9 目标而非在此宣称已覆盖（`P8-Fuzz-基线.md` §9）。
6. **`JPA-07-011`（GAP-3）未建档**——不在 P8 范围，入口文档 §2 判「不接」。
7. **真实 JFR / `.hprof` → `parser-*` → 引擎的端到端开销**——未测（POC-17 采集件二进制已删、观测契约是纯文本 ⇒ **D-285**），画像 §7 逐条挂账。

## 5. 偏差（编号池：本阶段 D **256~304**（49 行）、PD **86~103**（18 行）、R **75~82**（8 行）；逐条住入口文档 §5/§6/§7）

| # | 偏差（代表性） | 处置 |
|---|---|---|
| **D-256 / ADR-009** | C1 根因结论词表两套 | 以 §16.2 为唯一出处建 `ConclusionStatus`（六态 + `#[serde(other)] Unknown`）；`REJECTED` 归假设态不复制 |
| **D-257** | C4 存储同义表 + v1 旧库不会自动补表补列 | 复用三表加列 + 新建 `evidence_relation`/`diagnostic_session`；全部落 **v1→v2** 迁移步 |
| **D-260** | POC-17 的鸡生蛋（入口要求「完成」而引擎尚不存在） | 双阶段同一冻结数据集；数据集冻结后不得回改 |
| **D-264** | 第 8 个 fuzz 目标跨出 parser 层 | 输入面改为库里 JSON 列 + 合成序列双臂；§5 注入反证单独做 |
| **D-266 / D-277** | WP-P8-012 字面含 GUI；且初稿把命令组写成 `rootcause`、漏第四条 `relate` | O2 裁 CLI/headless 等价面；命令名逐字取仓内可执行名；台账该行 CONDITIONAL（UI 未交付） |
| **D-283** | `serde_json` 浮点往返不保 `float_roundtrip`（旧库读回数值漂移） | 加钉住用例 + 守护计数 41 → **42**；正确性问题，不在本轮做序列化开销画像 |
| **D-285** | POC-17 采集件二进制 `.jfr` / `.hprof` 采完即删 ⇒ 产品 parser 对本数据集零覆盖 | 登记 + 画像 §7 挂端到端对照臂；修 POC-17 报告把 WP 号写错的那处 |
| **D-289** | bench 的量级哨兵断言在落盘之前 ⇒ 受载轮次 22 行已打印、CSV 一行没写（**吞表**） | 断言后置 + best-of-3 取 **min**（抢占/降频只会让耗时变大）+ 注入反证；复现必须显式指 `/dev/null` |
| **D-290** | `JPA-04-012 §24.2` 五种边与 `JPA-02-010 §7.7` 七类关系之间**规范没有映射表**；§24.3 七维表只给值列种类 | visualization 侧自建合法端点表 + `validate()` 判红；不猜规范原文，缺表这件事就地登记 |
| **D-291** | §24.5 要求结论展示明确区分**五项**（已观测事实 / 统计推断 / 候选假设 / **已验证结论** / **未解决问题**），而 `evidence.rs` 初稿只建前三项、把结论节点一律标成 `STATISTICAL_INFERENCE` | `EpistemicStatus` 补到六变体（含 `NOT_RECORDED` 兜底）+ `for_node_kind` 对结论类返回 `None` + 唯一派生点 `for_conclusion(ConclusionStatus)` + `EpistemicMismatch` 缺陷 + `epistemic_counts()` 六行零计数保留 + 六条钉住用例；**D-266 的「只放数据模型与纯函数」上限不变** |
| **D-292** | 首个真跑到底的 `20-fuzz-smoke` 挖出**一条 P8 交付面之外的新崩溃**：`parse_gc_log` 在 118 位数字的单调轴上 `attempt to add with overflow`，而更上游的 `timeconv` 把 `f64 → i64` 的**饱和转换**当成合法值（`inf` 变 `i64::MAX`、`nans` 变 `0` ⇒ release 关溢出检查时轮转判定方向整个判反） | 按 P3 计划 §10「发现崩溃一律修 parser 或补边界」：换算口收紧 + 下游四处算术改全函数 + 锚点剔除计数披露；转写 **9** 条回归（`parser-gc-log/tests/fuzz_regressions.rs` 新建 7 条 + `parser-core/tests/fuzz_regressions.rs` 追加 2 条）且**先红后绿实测**；**该轮（`20261207T040310Z`）因此作废**，本清单所有读数取修复后的重跑轮 |
| **D-293** | **门禁脚本自己在判红分支上有两处缺陷**：双引号内的反引号被当命令替换（真去执行了 glob 出的文件名 / 会去跑 `cargo install cargo-fuzz`）、目标自检段用**跨目标累计** `rc` 判「本目标是否崩」——一条真崩于是被放大成六个跑满时限的目标「假崩」，若照这份日志写基线就会得出「P8 新目标 `detect_anomaly` 自己崩了」的假结论 | 改脚本而不是改结论（`local trc` 承接本目标退出码 + 中文书名号）；两条失败分支按 **PD-94** 各**真跑**一次（`.scratch/probe-gate/run.sh` 抽真函数体喂三种退出形态，12 条断言全过）；判定口径不动——收紧的是**归因精度**不是阈值 |
| **D-294** | 收口时发现 `git` index 已被清空 ⇒ P8 的 **283** 个新文件落到未跟踪，两条既有取证口径当场失效：单跑 `git diff --numstat` 只报 71 文件 / +6 852 行（整个 P8 新增面被静默漏掉），而「`git diff --stat fuzz/fuzz_targets/detect_anomaly.rs` 跑前跑后均 0 行」对未跟踪件是**空证据** | 体积改**双口径**（tracked diff + untracked 整份行数分桶，`.scratch/p8-size.py`）、注入反证改**双 sha256 + 补丁重放往返**、语料洁净改与 index 无关的 `find` 双测；新纪律：凡以 git 状态为证据必须先确认对象是 tracked 文件 |
| **D-295 / D-296** | **收口复算阶段查出三处「取证命令自己不可复算」**：`… \| grep -rhoE …` 在 BSD grep 2.6.0 下不读 stdin 而递归扫 `.`（差集 2 → 6 虚增、两进程 9 min 不退出），另两条 `grep -n` 因**断言跨行书写**与**Stage 0 字面量过期**而零输出——`grep -n` 的空输出与「事实不成立」同形，若当判据就会得出「守护用例不存在」的假结论 | 只修取证命令、不改任何结论：§9 三行改后可执行面命中 **0**、P8-G 三条 rc 全 0 且左右集合规模同印（16/60、38/10 126、4）；同类缺陷用 **python** 全仓扫（不再写一条 grep 以免踩同坑），`scripts/**/*.sh` 仅两处 `-r` 且都带文件操作数 ⇒ 门禁脚本无失守。登记 **PD-99** |
| **D-297** | 交付文档的表格存在两类**静默拆列**，共 13 行：单元内代码段没转义的裸竖线（GFM 只在未转义竖线上拆列，三列表被渲染成 6~9 列而**不报任何错**）与风险登记表 §变更记录 尾部多写的 `\| — \|` 幽灵第三列；本轮台账 12 行 / 风险主行 81 / 门禁 40 步全靠对这些表跑 `grep -c` 取证 | 只改转义与列结构、一字内容不动：`.scratch/fix-md-table-pipes.py` 修 6 行、`.scratch/fix-risk-log-rows.py` 修 7 行（含「剥占位后文本逐字相等」守卫）、新建只读检查器 `scripts/dev/md-table-check.py` 并接进 §9 与出口门复算（实测 **8 份 / 61 张表 / 缺陷行 0**，rc=0）；`docs/reports` 全量的 5 行 P4~P6 同族存量按 **PD-87** 不回改 |
| **D-298 / D-299** | `.gitignore` 的 `!poc/**/fixtures/**/*.log` 漏掉 `fixtures-jdk8/` ⇒ JDK 8 臂 **16** 份采集件永不入库（D-298，已放宽为 `fixtures*` 并按两测坐实 215 → 231）；入口 §4/§8 的四类 Stage 0 字面量（磁盘 29→19 GiB、不存在的 `data/` 落点、无现场的「rc=2」、CONDITIONAL 误挂 `31-poc-17`）全部按收口轮实测重写（D-299） | 见入口文档 §5 两行的处置列；配套复算命令已加进 §9 与 `scripts/dev/p8-exit-gate.sh`（新增 `231 / 0` 双测、`PROTO-rc=1`、`31-poc-17=PASS / 32-diagnosis-eval=PASS(CONDITIONAL)` 三段，读数见 `.scratch/p8-exit-gate-5.log`） |
| **D-300** | 交付文档引用的源码行号在收口终检里查出 **27 条漂移**（`xxx.rs:NNN` 口径登记前 67 条 / 登记后 85 条，§3.9 表格行解出 26 格锚点）（ADR-009 6 / 追溯矩阵 §3.9 存储行 5 / 本入口文档 16），其中一格把已实施的 v2 `missing_tables` 后置校验写成「目前只在 v1 跑」 | 活文档改当前实测行号、偏差行保留原文只加「写成轮 → 收口轮」对照；三条只读审计（行号引用、§3.9 符号-行号、每格用例数对日志复算）接进 §9 与出口门脚本；同轮另查出 §3.9 preamble 的 **2** 处同轮算账缺口（domain 分解 34 ≠ **+35** 漏 `diagnostic.rs` +1、visualization 的 28 条用例误记在模块本体文件而非 `evidence/tests.rs` / `compare/tests.rs`），按当前树重算改活文档并新增只读审计 `scripts/dev/p8-decomposition-audit.py`（⇒ 第 (4) 类）；终版留档 `.scratch/p8-exit-gate-6.log` |
| **D-301** | 交付文档 **29** 处「每轮收口必跑项」引用住在被整目录忽略的 `.scratch/`（15 件去重引用 48 处，`git check-ignore` 命中 15/15），干净 checkout 复跑 §9 的审计命令全部找不到文件 | 6 件常驻审计迁 `scripts/dev/`（内部 11 处互引用 + 文档 16 行 / 29 处同轮换号），9 种一次性取证件保持不入库并按「当轮取证件」引用；另撤销 `docs/reports/baseline/raw/**/*.log` 排除（112 件 / 536 KB）；迁移后 `bash scripts/dev/p8-exit-gate.sh` GATE EXIT=0、五个 rc 全 0，终版留档 `.scratch/p8-exit-gate-9.log`（采集件三测读数 0 / 0 / 231，防撞号按数值序）|
| **D-302** | 采集件双测的第 (1) 条 `git ls-files --others` 在 `git add` 之后实测 **0** 而不是 **231**，与「白名单没生效」的失败读数同形；`-6.log` / `-7.log` 仅此一格不同 | 补第三测 `git ls-files poc/poc-17-diagnosis`（实测 231，与磁盘同值）并把段标题写成「add/commit 后第 (1) 测归 0 属正常」；与 **D-294** 同族，凡 `git` 状态语义判据必须写明依赖 index 哪一侧 |
| **D-303** | 出口门与入口 §9 的「编号池上界（防撞号）」给出假上界 `D-299 / PD-99`，真值 D-302 / PD-102：正则 `D-2[0-9][0-9]` 封顶 2xx 使 3xx 新号零匹配，`sort -u` 又是字典序 | 三条 grep 换成值域无关、按数值序的 python 复算（§9 与 `scripts/dev/p8-exit-gate.sh` 同步），新读数 D-303 / PD-103 / R-82；终版留档 `.scratch/p8-exit-gate-9.log` |
| **D-304** | 迁入 `scripts/dev/` 的五件审计仍写死本机绝对路径或依赖 cwd：真 worktree 从 `/tmp` 调用 `md-table-check.py` 直接 `FileNotFoundError`，另四件读的是原工作树而非该检出 | 改为按脚本自身位置推导仓库根（`Path(__file__).resolve().parents[2]`；gate 用 `cd "$(dirname "$0")/../.."`），从 `/tmp` 直调五件读数与仓库根逐字一致 |

### 5.1 自审命中（定稿核对中命中并就地改）

1. **§24.5 被自己误读成三项**——`evidence.rs` 模块头与用例都写「三项」，是**照着初稿的建模反推的注释**。翻规范原文（`JPA-04-012:1990-2025`）才实证是五项，且缺的两项恰好是本轮新增的结论态面（`Confirmed` vs `Inconclusive` 同形 = 图谱把已验证结论与未收口问题画成一个框）。登记 **D-291**，`p8_views.rs` 第 4 条用例 `the_graph_does_not_flatten_three_conclusions_into_one_box` 是它的判红型反证（改回四项建模即红）。**教训**：注释不是证据，规范原文才是。
2. **上一轮 `20261207T025758Z` 的 `13-baseline=FAIL` 不是代码回归**——该轮 threshold 余量 ×25.1（判红线 15.0）看似「性能变差」，实为跑在 **D-289** 修复之前：该轮日志里 `grep -c '×3 采样'` = **0** 且无 `[contention]` 行。修复后手工复跑 ×11.6 PASS。**教训**：判红先问「被测代码是哪一版」，不要先去改阈值。
3. **手工复跑漏指 `/dev/null` 污染交付 CSV**——⇒ **PD-97**，处置是不删数据 + 画像逐字披露批次号 + 操作纪律升级。
4. **`EntityMapping` 计划预估 35、实测 38**——计划原文即写「须实测确认基线与增量」，故按实测口径落盘并把 +3 的出处点名（`diagnosis.rs` 9 条里含 C4 新建表映射），**不改计划文件**（PD-87 裁定）。
5. **追溯矩阵 §3.9 第 289 行原写假想模块名**——本轮整行重写为真实模块名 + 真实用例名（含 `p8_views.rs` 4 条实名），并复算 `git diff` 恰 1 增 1 删，未覆盖 §3.1~§3.8 历史行（D-280 用例名对账纪律的第三次命中）。
6. **`20-fuzz-smoke` 的日志一度把六个目标写成「因崩溃提前退出」**——真崩的只有 `parse_gc_log` 一个，另六个都以 `Done N runs in 121 second(s)` 正常收尾。若不逐目标核对 `fuzz/sessions/*/*.fuzz-log` 与 `fuzz/artifacts/detect_anomaly/`（空）就会写出「P8 新目标自己崩了」的假基线（⇒ **D-293**）。**教训**：一条真失败在累计退出码下会伪装成多条失败，**归因粒度必须落到最小可判单元**；取证脚本与被测代码同标准（**PD-94** 推广为 **PD-98**）。
7. **§9 的三条可复算命令自己不可复算**——(a) P8-G 第 2 条写成 `… | grep -rhoE …`，而本机 **BSD grep 2.6.0** 在 `-r` 无文件操作数时**不读 stdin** 而是递归扫 `.`（含数 GB 的 `target/`，两个进程 9 分钟未退出才 `kill -9`），同时上一级 `grep -v` 的剔行被忽略，差集从 **2 条**虚增到 **6 条**；(b)(c)「存储与映射基线」两条 `grep -n` 零输出，一因断言跨行书写（`assert_eq!(` 换行后才跟实参）、一因字面量是 Stage 0 的改动前基线（现为 `roster = 37usize` / `mapped >= 38`）。第一次跑时「差集 6 条」几乎被读成「新查出四条空承诺」，实为命令换源；小样探针（`.scratch/probe-g/`）+ 左右集合规模双测后才定位。登记 **D-295 / D-296** 与 **PD-99**（PD-94 的同一口径再推广一层：**取证命令的语义本身也要真跑一次**）。
8. **§4/§8 的 Stage 0 字面量与 `.gitignore` 白名单缺口**——按 PD-99 的「可复算命令当场贴跑」把环境读数与入库状态在收口轮重跑一遍，命中四类过期断言（磁盘 29 → 19 GiB、不存在的 `poc/poc-17-diagnosis/data/` 落点、无归档现场的「`--prototype` rc=2」、CONDITIONAL 误挂 `31-poc-17`）⇒ **D-299**，以及一处会让 JDK 8 可控子集臂 **16** 份 `gc.log` / `app.log` 永不入库的白名单漏项（`!poc/**/fixtures/**/*.log` 匹配不上目录名 `fixtures-jdk8`）⇒ **D-298**。两处都是改树 + 改文档、不改判定口径，复算读数落 `.scratch/p8-exit-gate-5.log`（双测 231 / 0、`PROTO-rc=1`）
9. **权威轮的 mtime 窗口一度看起来「被本轮踩过」**——`20261207T050530Z` 跑在本地 13:05~13:41，而 `crates/parser-gc-log/src/parser.rs` 等 **6** 个 src/tests 件的 mtime 落在 13:19~13:20（轮内），字面上像「跑门禁的同时有人在改代码」。两条实测把它判掉：现算 `src_digest` 逐字等于该轮 `summary.txt` 的 **827f62a20e81e405**（且轮内没有 `src_digest_end=` 行），以及该轮 `04-test.log` **已含** D-292 的 `parser-core` 7 条 + `parser-gc-log` 7 条回归（`grep -c 'test result: ok. 7 passed'` 命中）⇒ 结论是**内容不变的重复写入**，权威资格成立；三条命令已加进 §9 与 `scripts/dev/p8-exit-gate.sh`
10. **交付文档的源码行号引用查出 27 条漂移**——按 PD-100 的收口纪律把 P8 七份件的 `xxx.rs:NNN` 引用逐格对当前树复算（脚本 `scripts/dev/p8-line-ref-audit.py` / `scripts/dev/p8-trace-line-audit-strict.py`），命中 **6** 条 ADR 测试锚点下移、**5** 条追溯矩阵存储行失效（含一格把 v2 后置校验写成待办）、另有 **2** 处同轮算账缺口（domain 分解 34 ≠ 35 漏 `diagnostic.rs` +1、visualization 用例误记在模块本体文件）、**16** 条本入口文档的当轮实测行号过期；处置按「活文档改号 / 偏差行只披露」分类落地（⇒ **D-300 / PD-101**），并把三条只读审计接进出口门脚本。
11. **文档引用的 14 件工具全部住在被忽略的 `.scratch/`**——收口轮把 P8 交付文档的 `*.py|*.sh` 引用逐件跑 `git check-ignore`，查出「存在 15/15、被忽略 15/15」（范围 7 份 P8 交付文档、合计 48 处引用），其中 6 件 29 处被写成「每轮收口必跑项」；处置是迁 `scripts/dev/` 并同轮换号，一次性取证件保持不入库（⇒ **D-301 / PD-102**）。
12. **`git add` 会翻转一条取证判据**——采集件入库双测的第 (1) 测（`ls-files --others`）由 231 变 0，与它要防的缺陷读数同形；补 `git ls-files` 第三测并在段标题写死 index 依赖（⇒ **D-302**，**D-294** 同族）。
13. **「防撞号」段读出的是假上界**——正则 `D-2[0-9][0-9]` 值域封顶 2xx、`sort -u` 又是字典序，号池进 3xx 后该段一直返回 `D-297 / D-298 / D-299`（真值 302），照它起号必撞；已换成 python 数值序复算（⇒ **D-303 / PD-103**）。
14. **进了库还是跑不起来**——五件常驻审计写死本机绝对路径或依赖 cwd，干净 worktree 从 `/tmp` 调用即 `FileNotFoundError`；已改成按脚本自身位置推导仓库根并复验（⇒ **D-304**）。

## 6. 证据索引

| 证据 | 路径 |
|---|---|
| 唯一权威门禁轮（40 步） | `docs/reports/evidence/20261207T050530Z/`（逐 step log + `summary.txt` + `index.md` + `baseline/` 快照 + `raw/` 原始件） |
| POC-17 三件 | `poc/reports/POC-17-实验报告.md`（§6 原型臂 / §7 正式臂 / §10 门禁分工与反证）· `POC-17-构造面反证.md` · `poc/poc-17-diagnosis/{scenarios,groundtruth,prototype,detector}.rs` + `java/FaultApp.java` 十一场景 |
| 性能画像 | `docs/reports/baseline/P8-检测开销画像.md`（§0.1 含 PD-97 污染批次披露；生成口径 `.scratch/gen_p8_profile.py`）+ `docs/reports/baseline/{p8-detect,p8-root-cause,p8-arm-e2e}.csv` |
| Fuzz 基线 | `docs/reports/fuzz/P8-Fuzz-基线.md`（八目标 + 第 8 目标注入反证 + 崩溃闭环三件；`fuzz/sessions/` 不入库） |
| 追溯矩阵 | `docs/reports/JPA-P0-003-追溯矩阵.md` **§3.9**（12 WP + visualization + domain + storage + fuzz + arch 行，用例名逐个 grep 命中 `fn`） |
| 台账 / 风险 | `docs/reports/JPA-P1-工作包台账.csv`（WP-P8 十二行 `:86~97`，**97 行 / 96 条数据行**）· `docs/reports/JPA-P0-技术风险登记表.md`（主行 73 → **81**，R-75~R-82） |
| 入口判定 / ADR | `docs/reports/JPA-P8-入口门禁判定与合规偏差.md`（O1~O7 + C1~C9 + D-256~304 + PD-86~103 + R-75~82）· `docs/adr/JPA-ADR-009-根因结论词表与指纹投影口径.md` |
| 出口门复算 | **终版** `.scratch/p8-exit-gate-9.log`（6 件常驻审计迁入 `scripts/dev/`、gate 段改三测并把防撞号改成数值序之后的端到端复跑，采集件三测读数 0 / 0 / **231**，防撞号读数 D-303 / PD-103 / R-82）；`-7.log` 为迁移首跑，它与 `-6.log` 仅「采集件双测」一格不同（231 变 0，⇒ **D-302**），`-6.log` 降为**迁移前**留档，在 `-5.log` 之上追加 **D-300** 的三段复算：行号引用、每格用例数、模块级用例分解，前六段读数与 `-5.log` 逐字一致，`TABLE-rc=0`；P8-G 三条读数与 `-3.log` 逐字一致）· 中间态 `.scratch/p8-exit-gate-4.log`· `.scratch/p8-exit-gate-3.log`（**修 D-295/D-296 后**的权威复算：P8-G 三条 rc 全 0、left/right 规模齐、两条基线命令已有输出）与修前的 `.scratch/p8-exit-gate.log`、`.scratch/p8-exit-gate-2.log`（入口文档 §9 全量可复算命令逐条输出：编号池上界、台账 97 行 / 12 行 ACCEPTED / 非 14 字段行仍为 15 与 71、DOMAIN_TABLES 59 / ALL_TABLES 70、`SUPPORTED_SCHEMA_VERSION` 2、`EntityMapping` 合计 38、fuzz 目标 8、P8-G 三条差集、权威轮四判据 40 / 0 / 31+9 / FRESH）· D-295 的 grep 语义探针 `.scratch/probe-g/a.txt` · D-297 三件：只读检查器 `scripts/dev/md-table-check.py`（§9 末行，终版输出 `检查 8 份文档 / 62 张表，缺陷行 0`）+ 修复器 `.scratch/fix-md-table-pipes.py` / `.scratch/fix-risk-log-rows.py` · D-298/D-299 的三条复算（`.gitignore` 两测 231 / 0、`--prototype` rc=1、`summary.txt` 的 `31=PASS / 32=PASS(CONDITIONAL)`）与 `.scratch/gitignore.bak-d298` · 权威轮覆盖性复验（现算 `src_digest` == 轮内记录 `827f62a20e81e405`，且 `04-test.log` 内含 D-292 的 7 + 7 条回归 ⇒ §5.1 第 9 条）|
| 门禁脚本 | `scripts/quality-gate.sh`（`FUZZ_TARGETS` 八目标 + 集合相等断言 + `31/31b/32` 三步 + `run_step` 判红分支的 `env:target-vanished` 标注 + **D-293** 的逐目标 `trc` 归因与反引号改中文书名号）· `scripts/baseline.sh`（p8 三臂）· 轮内增量复验 `scripts/verify-increment.sh` · 取证探针 `.scratch/probe-gate/run.sh`（12 条断言真跑三条失败分支）· `.gitignore`（**D-298** 的 PoC 夹具白名单放宽为 `fixtures*`；改前后计数 215 → 231） |

## 7. 纪律偏差（代表性；PD-86~PD-103 全量住入口文档 §6）

| # | 纪律偏差 | 教训 |
|---|---|---|
| **PD-87** | 计划批准时正文止于 Stage 0（`src/{lib,main,…,detector,ev` 截断），Stage 1~9 未落盘 | 执行依据 = Todo 清单 + 入口文档 + 追溯矩阵 §3.9 + 台账 12 行；**不回改计划文件本身**（用户明确指令） |
| **PD-94** | 门禁脚本的**判红分支从未被执行过**（19 处「变量名后接全角标点」在 bash 3.2 + `set -u` 下是致命展开错误） | 任何带判定分支的脚本，其失败分支也必须至少跑过一次，否则「失败会怎么表现」只是假设 |
| **PD-95** | 控制台输出重定向进 `target/`，而同轮 `13-baseline` 会全量编译 ⇒ 取证件随目录消失 | 取证件落点不得住在本轮会被编译或清理的目录里（改 `.scratch/`） |
| **PD-96** | 权威轮与取证命令同机并发，废掉一轮 40 步（四处 SIGKILL/SIGTERM） | 权威轮跑期间前台不得编译/全仓扫描/跑基准；权威性前置三判据（40 行 / 0 红 / FRESH + digest 首尾相同） |
| **PD-97** | 非权威 bench 复跑漏指 `/dev/null`，22 行批次混进交付 CSV | 采集史不可伪造也不可选读：不删数据 + 逐字披露批次号与「不入表」判定；`/dev/null` 是硬性操作纪律 |
| **PD-98** | **取证脚本自身的失守**（PD-94 的同一口径推广到脚本本身）：门禁 `20-fuzz-smoke` 步的双引号反引号被当命令替换、自检段用累计 `rc` 归因、以及**本轮修脚本时新引入**的 `$trc，`——本机 bash 3.2.57 在 UTF-8 区域把紧跟全角标点的高字节读进变量名，`set -u` 下 `unbound variable` 直接炸掉整步 | 中文提示里不得出现裸反引号（一律「」）与不带花括号的变量（一律 `${var}`）；**改门禁/取证脚本后其失败分支必须被真跑一次才允许起新轮**（本轮 `.scratch/probe-gate/run.sh` 抽真函数体喂三种退出形态、12 条断言全过才起轮）；归因粒度落到最小可判单元，否则一次失败伪装成多次失败 |
| **PD-99** | **管道里的 `grep -r` 换源未被发现，且集合断言只印差集不印集合规模**（D-295 / D-296 的纪律面）：沿 GNU 习惯把 `-r` 当递归标志写进取证命令，没验过「有 stdin 管道时它到底读谁」；于是「换源」表现为「差集凭空多出四条」，极易被误读成**新查出的空承诺**而不是命令写错 | 四条新纪律：(1) 管道下游只允许 `grep` / `-h` / `-o`，要递归必须显式给目录操作数；(2) 差集与计数断言必须同时打印**左右集合规模**（本轮 38 / 10 126 / 2）；(3) 可能长跑的取证命令先在小样目录验语义再上仓库根，且一律 `< /dev/null` + 限时；(4) 写进「可复算块」的每条命令必须当场贴跑并核对「有输出 + 输出可解释」——`grep -n` 的空输出与「事实不成立」同形 |
| **PD-100** | 文档里的「退出码 / 路径 / 环境读数 / 入库状态」四类断言没有回归防护，Stage 0 字面量被后续件当事实照抄（D-298 / D-299 的纪律面） | 收口轮逐条重跑 + 「Stage 0 值 → 收口值」双列披露；入库与否一律 `git ls-files --others --exclude-standard` 与 `find … \| git check-ignore --stdin` 两测定律，白名单必须逐目录名核验实际命中 |
| **PD-101** | 源码行号被当成稳定锚点使用：实施阶段正常加行就让 27 条引用错位，最坏一条把已交付的加固读成欠账（**D-300** 的纪律面）；同轮还查出 **2** 处**行号审计查不出来**的算账错（分解少一项、归属写错文件） | 锚点一律以符号名为主、行号为辅；活文档收口轮重新取号，历史偏差行只追加披露不覆写；四件只读审计定为每轮收口必跑项并进出口门脚本——`scripts/dev/p8-line-ref-audit.py`（行号漂移）、`scripts/dev/p8-trace-line-audit-strict.py`（§3.9 符号-行号）、`scripts/dev/p8-claim-count-audit.py`（每格用例数对权威轮日志）、`scripts/dev/p8-decomposition-audit.py`（分解之和 == 声称总数 + 逐文件增量） |
| **PD-102** | 工具路径的入库属性没跟引用一起验（48 处引用、15/15 被忽略），`git` 状态语义判据未在提交前后各取一次读数（231 在 `git add` 后翻成 0）（**D-301 / D-302** 的纪律面） | 「可复算命令」块里的每一件必须能被 checkout 得到，一次性取证件显式标注「不入库」；依赖 `git` 状态的判据须写明它看 index 哪一侧；入库还不算完，工具必须与 cwd / 本机绝对路径无关（⇒ **D-304**） |
| **PD-103** | 防撞号段每次都输出三行编号，实际从 D-300 起就在读一个不再匹配号池的正则（值域封顶 2xx + 字典序 sort）——失败形态是「读数正常但值是旧的」（**D-303** 的纪律面） | 收口自检加一问：这个 grep 的值域与排序序在号池增长后还覆盖当前值吗；定长正则 / 字典序取上界的判据一律改数值序，并同时输出「上界」与「总数」以便互相印证 |

## 8. 本轮没有做、不得被读成已做的事

1. **UI / Desktop 未交付**：`nav.rs` 的 `View` 仍三项，Anomaly / Root Cause 无对应页；`visualization` 只有数据模型与纯函数（O2，D-266/D-277/D-291 同纪律）。
2. **A1 精度门槛未达**：P 0.667 / R 0.462 / Top-1 0.143 / Traceability 0.800 四项判红（评测分片 7 场），**门禁 PASS 不等于指标达标**。
3. **强态结论在本数据集不可达**：七场只出 `POSSIBLE`(5) + `UNDETERMINED`(2)，`CONFIRMED`/`STRONGLY_SUPPORTED` 零出现（数据集无第二时间窗与变更事件源，非引擎可修）。
4. **一切评测只在 macOS 单机**：POC-17 十一场景 + 门禁全部本机 Darwin arm64（+ JDK 8 x86_64 可控子集）；JDK 11/17/25、容器臂、Linux/Windows 运行面**未测**（R-81，不得写「已兼容」）。
5. **V1.1+ 七项显式 Unsupported**（O6/D-262）：季节性基线、多变量统计、在线增量、贝叶斯评估、历史案例检索、跨服务聚合、自动部署事件关联。
6. **POC-16 未执行**（`poc/` 无该目录，`JPA-09-004 §24.5` 的另一半入口条件仍挂账 ⇒ D-260 只裁 POC-17）。
7. **端到端产品链路开销未测**：真实 `.jfr` / `.hprof` 采完即删（D-285），`parser-*` → 引擎的对照臂在画像 §7 挂账；100k 点以上规模档未跑。
8. **`analysis-root-cause` 无 fuzz 目标**（第 9 目标待「外部导入结论 JSON」这一真不可信面立项时再建）；**版本停 0.5.0 未 bump**（§1.1）。
