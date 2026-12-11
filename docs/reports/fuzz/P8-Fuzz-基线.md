# P8 Fuzz 基线（计划 §Stage 9：八目标各 ≥120 s + 受控注入反证 + 崩溃闭环）

依据 P8 计划 §Stage 9「`FUZZ_TARGETS` 七 → **八**；首个跨出 parser 层的 fuzz 目标」，结构逐节对齐 `P7-Fuzz-基线.md`（§0~§9 十节不动）。与 P7 的差别有三处，均照实登记：

1. **目标数 7 → 8**：新增第 8 目标 `detect_anomaly`（P8 `analysis-anomaly` 的「反序列化 + 统计核」面）。落点与理由登记在入口文档 **D-264**。
2. **它是第一个「测不到 parser」的目标**：前七个目标的输入面是外部不可信文件字节；本目标的同等性质输入面是**库里存的 JSON 列**（`signals_json` / `policy_json` / `quality_json` / `lifecycle_json` / `baseline_json`，见 `crates/data-access/src/entity_store/diagnosis.rs`）——来源包括旧版本写下的行、别的机器导出的库、手工改过的 sqlite 文件。
3. **驱动件从一次性脚本改为入库脚本**：P7 用的是 `.scratch/run-p7-fuzz-baseline.sh`（不入库），P8 直接由 `scripts/quality-gate.sh --fuzz --fuzz-seconds 120` 的 `20-fuzz-smoke` 步承担，故**基线与门禁同一入口、同一轮**，不需要另证「驱动件与交付件是否同一份代码」。

本文逐字转录全部关键行作为可审面。原始会话件目录 `fuzz/sessions/20261207-132401/`（门禁权威轮）与两个实验副本 `fuzz/sessions/probe-20261207/`、`fuzz/sessions/rerun-clean-20261207/` 都不入库（`.gitignore` 排除）。

## 0. 结论速览

| 项 | 实测（权威轮 `20261207T050530Z`） |
|---|---|
| 八目标基线 | 全部 **rc=0 / deadly=0 / unrecognized=0**；每目标 fuzzer 计时 121 s、门禁侧墙钟 121~125 s（门槛 ≥120 s 满足） |
| 基线执行总量 | **1 028 288** 次（逐目标见 §4） |
| 新崩溃（本轮） | **0 条**。跑前后 `fuzz/artifacts` 差集 = 0（都是 §1 第 3 条那 **7** 份历史现场）；入库种子未被 libFuzzer 回写的证据用**与 index 无关的双测**：`find fuzz/corpus -type f ! -name README.txt \| wc -l` = **175**、字节和 = **2 412 198**，与 §3 逐目录计数（18/18/19/22/20/27/26/25）逐字相符——**不用 `git status` 判**，因为该目录下 25 条新种子本轮是未跟踪件（⇒ **D-294**） |
| **P8 阶段累计新崩溃** | **1 条**——`parse_gc_log` 的 `attempt to add with overflow`（在 P8 首个真跑到底的轮 `20261207T040310Z` 里挖出，该轮因此作废）。已按 P3 计划 §10 修 parser 并转写 **9** 条回归用例（先红后绿实测），**本节不是「P8 从未崩过」**，而是「崩过一条、已闭环、修复后本轮不复现」，逐条见入口文档 **D-292** 与本文 §6 |
| 注入反证（第 8 目标） | `ORACLE-PROBE`（31 字节）→ **rc=1** + `panicked at fuzz_targets/detect_anomaly.rs:522:39: index out of bounds: the len is 0 but the index is 31` + `ERROR: libFuzzer: deadly signal` + 现场 `fuzz/artifacts/detect_anomaly/crash-e2705dd0335ec58f2c3a87f650de8eb2e56578ac`（已就地删除，目录回到 0 份）；实验后回滚以**双 sha256 + 补丁重放往返**证明（`git diff --stat` 对该未跟踪件恒空、不作证据 ⇒ **D-294**），见 §5 |
| 回滚干净复跑 | `detect_anomaly` **rc=0 / 183 030 runs / 121 s / deadly=0 / unrecognized=0**（`-seed=20261207` 锚定可复现，见 §7） |
| 语料 | **175 条 / 2 412 198 B**（jfr 18 / gc_log 18 / thread_dump 19 / profile 22 / hprof 20 / otel 27 / bridge_frame 26 / **detect_anomaly 25**；不含 `fuzz/corpus/README.txt`） |
| 上一同口径轮 | `20261205T163616Z` 的 `20-fuzz-smoke` 同样 **8/8 rc=0、新增崩溃 0**，合计 234 962 次执行 ⇒ 本轮结论**同口径复现**（该轮整体不作权威，理由见 §1 末） |

**结论**：八目标基线零新崩溃、注入反证证明第 8 目标的预言机非空转、崩溃闭环以「现场在位 + 转写用例先红后绿 + 修复后不复现」成立。**PASS（本轮零新崩溃；P8 阶段那条真崩溃的处置记录在 §6，不写成「从未崩过」）**。

## 1. 前置核实

1. `cargo +nightly fuzz --version` 可用；`run_fuzz_smoke()` 开头先做清单一致性断言——`FUZZ_TARGETS` 与 `fuzz/fuzz_targets/*.rs` 的 basename 排序逐字相等（`quality-gate.sh:473-478`），八个名字实测一一对应。
2. 八个语料目录跑前都存在（`quality-gate.sh:479-484` 缺任一目录即 `return 3` 前置失败），`fuzz/corpus/README.txt:222-249` 是 `detect_anomaly` 25 条种子的唯一出处清单。
3. 跑前 `fuzz/artifacts` 已有 **7** 份历史现场（`parse_thread_dump` 3 / `parse_gc_log` 3 / `parse_jfr` 1），前六份是 P3~P5 已闭环的旧崩溃样本，`parse_gc_log` 新增的那份 `crash-c4a91ed39cd50812214be290bed287ff88e32ffd`（6 621 B / 56 行 JDK 21 统一日志）是 **P8 首个真跑到底的轮**挖出的溢出崩溃（⇒ **D-292**）——**按纪律不删现场**，闭环证据是转写用例而不是二进制现场本身；`fuzz/artifacts/detect_anomaly/` 跑前为空目录，本轮**不新增**。
4. 每个目标日志 `grep -c 'unrecognized flag'` **均为 0**（P4 §6 踩过的假 flag 坑连续多轮未再踩；时长一律用 `-max_total_time=120` 而非 `-duration`）。
5. **种子有效性本身被测**（P8 新增的一道前置）：`crates/analysis-anomaly/tests/fuzz_seeds.rs` 五个用例断言「每条 JSON 种子至少被四个可解型之一接住」「故意坏的负例逐条在白名单内」「至少两条种子真正抵达统计核」。缺了这道断言，拼错一个键名的种子照样过 `20-fuzz-smoke`（它只看「目录存在 + 跑完不崩」），而 libFuzzer 从中学不到任何有效前缀——那是 **PD-10** 族在 fuzz 侧的同形失守。
6. 上一轮 `20261205T163616Z` 整体不作权威件（`target/` 事故，入口文档 **PD-95**），但其 `20-fuzz-smoke` 步独立成立、未被同一缺陷影响（该步不读 `build-time.csv`），故保留作 §4 的同口径复现对照，不作权威读数。
7. **本轮的失败归因口径与作废轮不同**（入口文档 **D-293**）：`run_fuzz_smoke()` 用 `local trc` 单独承接**每个目标**的退出码，`20-fuzz-smoke.log` 里「哪个目标崩」可直接读出——作废轮 `20261207T040310Z` 用的旧写法把一条真崩放大成六个跑满时限的目标「因崩溃提前退出」。该脚本修复的两条失败分支按 **PD-94** 各真跑过一次（`.scratch/probe-gate/run.sh` 抽真函数体喂三种退出形态，`PASS=12 FAIL=0 PROBE-OK`），故本文读到的「八目标全 ✓」不是脚本自证的空话。

## 2. 第 8 目标的形状与被测面

`detect_anomaly.rs`（539 行）直接驱动 `jpa_analysis_anomaly` 的四层入口：`model::MetricSeries`（校验/取值）、`baseline::RollingBaseline`（滚动统计/隔离/冻结 + 两条 `Unsupported` 出口）、`detectors::*`（threshold / threshold_below / trend / change_point / statistical / burst / correlate / multivariate_model）、`pipeline::*`（`DetectionPipeline::detect` / `detect_one` / `assemble_candidate` / `group` / `grade` / `should_suppress` / `advance`），外加 `domains::detect_domain` 的八域臂。**不经 `jpa_fuzz::drive()`**——与 P7 的 `parse_bridge_frame` 同形，这正是 §0 差别 (3) 要求单独对它做注入反证的根因。

两条臂共用同一份字节：**(a) 解码臂**先试 `serde_json::from_slice::<MetricSeries>`，成功则走四层；**(b) 合成序列臂**把字节按 8 字节一段 `f64::from_le_bytes` 直接构造成 `MetricSeries`。合成臂是必需的，因为随机字节几乎不可能正好是合法 JSON——只喂解码的话统计核一次都跑不到，得到的绿灯是假的（模块头明写此理由）。

目标体内**自带六道预言条件的断言**（任一失守必须崩而不是静默），其中三条是可执行断言：

| # | 条件 | 体内的强制形式 |
|---|---|---|
| 1 | 反序列化只给 `Result`，读侧永不 `unwrap` | 全程 `let _ = serde_json::from_slice::<…>` / `unwrap_or_default()` / `unwrap_or_else(…)` |
| 2 | 非有限值必须被拒收而不是折成 0 | `MetricSeries::validate()` + 各统计核的 `is_finite()` 护栏，由位模式臂真正撞上 |
| 3 | 除零护栏 | `deviation_permille` / `zscore` / `to_expected_range` 吃 `0.0` / `NaN` / `f64::MAX` |
| 4 | 样本不足 ⇒ `InsufficientSamples` 而非 `Ok(None)` | `min_samples = data.len() % 64` 含 0 |
| 5 | 硬门不可绕过 | `assert!(… 不可比却交付回归类候选 ⇒ 崩)`（`detect_anomaly.rs:431-438`） |
| 6 | `Unsupported` 必须真的返回 `Err` | `assert!(method.is_supported() \|\| outcome.is_err())`（:324-327）与 `assert!(grouping.is_supported() \|\| aggregated.is_err())`（:484-487） |

## 3. 语料

175 条，逐目录计数见 §0。`detect_anomaly` 的 25 条（18 055 B）分三型：**真实序列 2 条**（POC-17 真机 gc.log 派生的 `01-series-real-gc-pauses-s03.json` 2 337 B / `02-…-s07.json` 5 354 B）、**JSON 形状与坏值 19 条**（乱序点、空序列、陌生单位标签、陌生 `Presence` 标签、全零策略、无符号字段写负数、裸 `null`/数组/字符串文档等）、**位模式合成 5 条**（`.bin`：NaN/±inf/次正规/-0.0/全 1 位、阶跃、常数序列、位流噪声、固定种子随机游走）。真值来源与逐条变换写在 `fuzz/corpus/README.txt:222-249`（含 sha256/16，可用于确认「你跑出来的种子和报告里写的是同一份」）。

fuzz 语料**不做真值对账**、不跨 **R-77** 的标定/留出线——S07 的真值故障不是 GC，这里只取它的时间序列形状（README 逐条已如此声明）。

## 4. 基线实跑（门槛：每目标 ≥120 s，沿用 P3 §10 / P4 / P5 / P6 / P7 口径）

命令（逐目标，`quality-gate.sh:496-503`）：

```
CARGO_NET_OFFLINE=true cargo +nightly fuzz run <target> <session>/<target> -- \
  -max_len=65536 -timeout=60 -rss_limit_mb=4096 -max_total_time=120
```

| 目标 | 权威轮 runs | 权威轮 Done 秒 | 对照轮 runs（163616Z） | rc | deadly | unrecognized |
|---|---|---|---|---|---|---|
| parse_jfr | 1 384 | 121 | 279 | 0 | 0 | 0 |
| parse_gc_log | 2 981 | 121 | 932 | 0 | 0 | 0 |
| parse_thread_dump | 19 717 | 121 | 4 181 | 0 | 0 | 0 |
| parse_profile | 14 652 | 121 | 2 966 | 0 | 0 | 0 |
| parse_hprof | 80 177 | 121 | 23 691 | 0 | 0 | 0 |
| parse_otel | 55 393 | 121 | 9 741 | 0 | 0 | 0 |
| parse_bridge_frame | 663 836 | 121 | 67 557 | 0 | 0 | 0 |
| **detect_anomaly** | 190 148 | 121 | 125 615 | 0 | 0 | 0 |
| 合计 | **1 028 288** | — | 234 962 | — | — | — |

读数出处是本轮归档件 `docs/reports/evidence/20261207T050530Z/20-fuzz-smoke.log` 的逐目标 `Done N runs in 121 second(s)` 行（提取脚本 `.scratch/p8-fuzz-reads.py`；八段合计恰等 1 028 288，与逐行转录互校）。八目标全部走 `✓ <t> 实跑 N s（时限触发退出）` 分支，墙钟 **121~125 s**，无一条 `报崩` / `提前退出` / `unrecognized flag`。末行 `Done: 175 个入库种子喂全部目标各 120 s（时限由 -max_total_time 触发），新增崩溃 0 个`。**detect_anomaly 的单位时间执行数在八个目标里排第二**（仅次于 `parse_bridge_frame`；单条输入是一次数值序列上的纯内存计算，无 IO、无大块分配），这一条与 P7 的 `parse_bridge_frame` 同理——执行数高只说明单次便宜，**不等于分支覆盖高**（§8）。

## 5. 反证：零崩溃不等于预言机空转

若只报「八目标全绿」，无法区分「代码健壮」与「注入根本走不到 / sanitizer 没挂上 / 本目标其实一次都没跑到统计核」。故对**新目标 `detect_anomaly`** 的 `fuzz_target!` 体内注入一处运行时越界（下标取 `data.len()`，绕过编译期 const 折叠；前缀 `ORACLE-PROBE` 保证只有探针触发）：

```
if data.starts_with(b"ORACLE-PROBE") {
    let v: Vec<f64> = Vec::new();
    let i = data.len();            // 运行时下标，绕过编译期 const 检查
    let _ = std::hint::black_box(v[i]);
}
```

探针 `ORACLE-PROBE-above-should-panic`（**31** 字节，临时写入探针专用会话副本 `fuzz/sessions/probe-20261207/`——**不写 `fuzz/corpus/`、也不动权威轮的会话目录 `fuzz/sessions/20261207-132401/`**）喂入后，`.scratch/probe-detect-anomaly.log` 的关键行逐字转录：

```
thread '<unnamed>' (28317783) panicked at fuzz_targets/detect_anomaly.rs:522:39:
index out of bounds: the len is 0 but the index is 31
==51293== ERROR: libFuzzer: deadly signal
SUMMARY: libFuzzer: deadly signal
MS: 0 ; base unit: 0000000000000000000000000000000000000000
ORACLE-PROBE-above-should-panic
artifact_prefix='…/fuzz/artifacts/detect_anomaly/'; Test unit written to …/fuzz/artifacts/detect_anomaly/crash-e2705dd0335ec58f2c3a87f650de8eb2e56578ac
```

退出码 **rc=1**、`grep -c 'unrecognized flag'` = **0**（证明 `-max_total_time` 与 `-max_len` 都是被真识别的 flag，探针不是靠参数写错才红）。即：sanitizer 确实挂在被测路径上，一旦该路径出现越界会被 libFuzzer 判红。**预言机有效**。

**回滚证据用双哈希而不是 `git diff --stat`**：`fuzz/fuzz_targets/detect_anomaly.rs` 是**未跟踪件**（`?? fuzz/fuzz_targets/detect_anomaly.rs`），`git diff --stat` 对它恒为空、证明不了任何事（这一点在收口时被实测推翻，登记 **D-294**）。本轮改用：注入态 sha256 = `a1c590dd6b3faa600f61890a5da192df40537493f1e938823583de24270ad2e7`（545 行 / 23 403 B）→ 删除探针块后 sha256 = `6030af3e261e0d6bdb4fe6b0377f631a35cd1e46723358f15ef0ab329942e74b`（538 行 / 23 006 B）→ **再同一补丁重放一次得到 `a1c590dd…` 逐字相等**（往返可复现，故 538 行那份就是注入前的原文件）。探针崩溃件 `crash-e2705dd0335ec58f2c3a87f650de8eb2e56578ac` 就地删除，`ls fuzz/artifacts/detect_anomaly/ | wc -l` = **0**。

## 6. 崩溃闭环：P8 阶段真崩过一条（**D-292**），修复后本轮零新增

**本轮零新崩溃不等于 P8 从未崩过**。P8 首个真跑到底的轮 `20261207T040310Z` 在 `parse_gc_log` 上挖出一条 `attempt to add with overflow`——它不在 P8 的任何交付面上（被测的是 P3 遗留的 GC 日志解析器），但按 P3 计划 §10「发现崩溃一律修 parser 或补边界」的口径必须就地闭环，且**该轮因修 `src/` 而作废**（不再满足 **PD-96** 的 `src_digest` 起末相同）。闭环四件，逐件可核：

1. **现场不删**：`fuzz/artifacts/parse_gc_log/crash-c4a91ed39cd50812214be290bed287ff88e32ffd`（6 621 B / 56 行）留在原地；触发点是第 30 行装饰器的 uptime 写成 **118 位数字**（前后行是合法的 `0.117s` / `0.150s`）。`fuzz/artifacts/` 按 `.gitignore` 不入库，故本文转录关键行而不是把哈希说成可取得件。
2. **转写回归 9 条**：新建 `crates/parser-gc-log/tests/fuzz_regressions.rs`（**7** 条，该 crate 此前只有 `src/tests.rs`，按四个兄弟 crate 的同名文件范式补齐）+ `crates/parser-core/tests/fuzz_regressions.rs` 追加 **2** 条钉换算口。
3. **先红后绿实测**：修复前 `cargo test --offline -p jpa-parser-gc-log --test fuzz_regressions` 得 `5 failed; 2 passed`，其中 `event_payloads_carry_no_saturated_monotonic_axis` 报的正是 `parser.rs:516: attempt to add with overflow`（同一行、同一消息，与 fuzz 现场同态）；修复后同命令 `7 passed; 0 failed`。换算口收紧的波及面由 `-p jpa-parser-core -p jpa-parser-thread-dump -p jpa-parser-jfr -p jpa-data-format` 四 crate 同轮全绿证明，**不是靠推理**。
4. **修复后不复现**：本轮（权威轮）同一目标喂同一批 175 条种子跑满 ≥120 s，`fuzz/artifacts` 跑前后差集 = **0**。

防过度收紧两条同轮跑过：`valid_gc_log_still_parses_after_the_overflow_fix`（合法日志仍合成恰好一轮 GC）与 `a_real_rotation_is_still_detected`（真回退 12.010 s → 0.005 s 照旧判轮转），边界内侧另钉 `9223372036.000000000s → Some(9_223_372_036_000_000_000)`——**换算口收紧不得把真轮转一并拒收**，否则是拿崩溃换沉默。

本轮另两件常规证据在位：**注入现场清理**（探针崩溃件在 `fuzz/artifacts/detect_anomaly/` 就地删除，该目录回到 **0** 份；回滚证据是 §5 的 sha256 往返而不是 `git diff --stat`——后者对该**未跟踪件**恒为空；探针字节从未进 `fuzz/corpus/`，由 §0 的 175 条 / 2 412 198 B 双测兜住）与**回滚后复跑零崩溃**（见 §7）。

若将来 `detect_anomaly` 自己崩了，转写位置是 `crates/analysis-anomaly/tests/fuzz_regressions.rs`（`fuzz/fuzz_targets/detect_anomaly.rs:34-39` 的模块头明写该落点）；**该文件本轮仍不创建**——第 8 目标本轮一次都没崩，按 P7 §6 同口径不为凑数建空件。

## 7. `detect_anomaly` 干净复跑（-seed 锚定）

回滚注入后，从入库语料的新副本 `fuzz/sessions/rerun-clean-20261207/`（`cp -R fuzz/corpus/detect_anomaly/.` 得到）重跑并显式 `-seed=20261207` 锚定可复现，命令逐字：

```
CARGO_NET_OFFLINE=true cargo +nightly fuzz run detect_anomaly fuzz/sessions/rerun-clean-20261207 -- \
  -max_len=65536 -timeout=60 -rss_limit_mb=4096 -max_total_time=120 -seed=20261207
```

实测 **rc=0 / `Done 183030 runs in 121 second(s)` / `deadly=0` / `unrecognized flag=0`**（`.scratch/rerun-detect-anomaly.log`），跑后 `fuzz/artifacts/detect_anomaly/` 仍为**空目录**。`-seed` 生效证明本轮读数不是碰运气；执行数 183 030 与 §4 基线的 190 148 不同是 seed 不同导致的探索路径差异，不影响「零崩溃」结论。

## 8. 覆盖率解读与不外推声明

本轮只证「八目标在 sanitizer 下各跑 ≥120 s 无新崩溃」+「第 8 目标预言机有效」，**不据此外推「异常检测内核无任何内存安全缺陷」**：

- fuzz 是概率性抽样，覆盖率受语料形状与 `max_len=65536` 上限约束；`detect_anomaly` 的高执行数反映单次计算便宜，不等于分支覆盖高。
- 本目标覆盖的是**库内的解码 + 统计 + 流水线臂**，不含 SQL 层：`data-access::entity_store` 的 JSON 列读写（真正会遇到「旧库一行坏数据」的位置）另有 `crates/data-access/tests/` 的迁移与读回用例兜底，两者不能互证。
- **根因侧（`analysis-root-cause`）本轮不进 fuzz 图**：它的输入是上游检测结果而非不可信字节，且 POC-17 正式臂已覆盖其全链路；这一条登记给 §9。

## 9. 残留观察项（登记给下一轮）

- `detect_anomaly` 语料可从「单条序列 / 单个信号集」扩展到「多序列 + 多窗口 + 跨指纹配对」，当前 25 条以单序列为主，`correlate` 的配对分支只由体内自造的两条结果触达。
- **`analysis-root-cause` 未做 fuzz 目标**（目标数停在 8）：假设装配 / 证据溯源 / `conflicts` 全对枚举三段的输入面是库内对象，若下一轮引入「外部导入的根因结论 JSON」这一真实不可信面（`JPA-06-004` 的报告导出回读），应补第 9 目标而非在此处宣称已覆盖。
- 加长轮（P6 曾对 `parse_otel` 单开 303 s）本轮未对新目标单独加长；`detect_anomaly` 的 `pipeline` 臂分支多，值得下一轮单开一轮定向加长（尤其 `advance` 的 6×7 全对与 `should_suppress` 的分钟数越界族）。
- §5 的注入探针每次都要重做一遍才能证明「本轮的预言机是活的」——它是**轮级证据不是历史资产**，不得引用 P7 的 bridge_frame 探针结果代替本轮。
