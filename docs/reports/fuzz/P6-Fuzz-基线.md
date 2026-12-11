# P6 Fuzz 基线（计划 §6.3：六目标各 ≥120 s + 受控注入反证 + 崩溃闭环）

依据 P6 计划 §6.3：「nightly + sanitizer 六目标各 ≥120 s，写 `docs/reports/fuzz/P6-Fuzz-基线.md`，含『受控注入 panic 反证预言机有效』与崩溃闭环（现场入库、种子入 `corpus/`、复跑零崩溃）」。结构逐节对齐 `P5-Fuzz-基线.md`（§0~§9 九节不动），差别在 **§6**：P5 那一节写的是「本轮唯一真发现的闭环四件」，本轮**零新崩溃**，因此 §6 改为写「闭环三件在位」的可核验证据——没有新崩溃时不编造处置记录（先例 P4 §6「本轮转写回归用例 0 条」）。

原始会话件目录 `fuzz/sessions/20261203-232350-p6-baseline/` 与基线日志（`.scratch/p6-fuzz-baseline/`，一次性驱动件）**均不入库**（`.gitignore:76` 排除 `.scratch/`；与 P4/P5 同口径，⇒ P4 清单 **PD-12**），本文逐字转录全部关键行作为可审面。`fuzz/sessions/` 下的语料快照是基线轮起点的只读副本；跑完后 `git status --porcelain fuzz/` 为空 ⇒ **`fuzz/corpus/` 全程未被 libFuzzer 回写**。

## 0. 结论速览

| 项 | 结果 |
|---|---|
| 目标数 | **6**（第 6 目标 `parse_otel` 本轮首次进基线；`FUZZ_TARGETS` 五 → 六，`scripts/quality-gate.sh:95`） |
| 基线实跑 | 六目标各 `-max_total_time=130`，实跑 **132~147 s**（全部 ≥120 s 门槛），**六目标全 rc=0、零崩溃**；跑前跑后 `fuzz/artifacts` 差集 **0** |
| 第 6 目标读数 | `parse_otel` **44 741 runs / 131 s**（exec/s 341，cov 3242 → 3978）；加长轮 **303 s / 145 864 runs / cov 3978 → 4218**（`-seed=20261203` 显式生效，`INFO: Seed: 20261203` 证实）；回滚后原样复跑 **80 121 runs / 131 s / deadly=0** |
| 真实崩溃 | **0 条**。P5 的 `grammar.rs:1000` 修复以回归种子 `18-deadlock-bare-quoted-colon.txt` 参与本轮重放：`parse_thread_dump` INITED #19 → `Done 21879 runs in 131 second(s)` **零崩溃**（P5 基线轮正是在该目标崩的） |
| 执行总量 | 基线六目标 **151 383** 次执行 + 加长 145 864 + 回滚复跑 80 121 = **377 368**（另有注入轮 `-runs=100` 上限的探测执行，不计入基线口径） |
| 注入反证 | 探针改指 **`parse_otel`**（理由见 §5）：`ORACLE-PROBE` → **rc=1** + `panicked at src/lib.rs:27:39` + `deadly signal` + 现场 **31 B**；实验后回滚，`git diff --stat fuzz/src/lib.rs` 跑前跑后均 **0 行** |
| 语料 | 97 → **124 条 / 2 313 775 B**（jfr 18 / gc_log 18 / thread_dump 19 / profile 22 / hprof 20 / **otel 27**；不含 `fuzz/corpus/README.txt` 20 785 B） |
| 门禁接入 | `run_fuzz_smoke` 的集合相等断言（`quality-gate.sh:441`：`FUZZ_TARGETS` vs `fuzz/fuzz_targets/` 目录）**OK（6/6）**，证据 `docs/reports/evidence/POST-DOCS-VERIFY-P6R3-fuzz-otel-smoke.txt:16` |

## 1. 前置核实

1. `cargo +nightly fuzz --version` 可用（nightly 工具链沿 P3~P5 配置，`fuzz/` 在 workspace `exclude` 名单里）。
2. **跑前 `git diff --stat fuzz/src/lib.rs` = 0 行**（写进 `.scratch/p6-fuzz-baseline/pre-lib-dirty.txt`）——这是注入轮「回滚后可证明回到原状」的基准；跑后再取一次仍是 0 行（`post-lib-dirty.txt`）。
3. 六个语料目录跑前都存在，`fuzz/corpus/README.txt` 有 `## parse_otel（27）` 段且逐条带来源；`fuzz/seed-corpus.sh` 是唯一生成器（该文件内 30 处 `parse_otel` 引用含生成段与溯源注释）。
4. **跑前跑后 `fuzz/artifacts` 差集 = 0**：跑前已有 **6** 份历史现场（`parse_gc_log` 2 / `parse_jfr` 1 / `parse_thread_dump` 3），跑后仍是那 6 份，`parse_otel` 目录在注入实验清理后为空——六个目标本轮没有留下任何新现场。
5. 每份日志 `grep -c 'unrecognized flag'` **均为 0**（含带 `-seed=20261203` 的加长轮；P4 §6 踩过的 `-rng_seed` 假 flag 坑连续第三轮没有再踩）。
6. 驱动脚本本轮相对 P5 的四处改动全部可核：目标 5 → 6、注入对象 `parse_hprof` → `parse_otel`、加长对象 `parse_hprof` → `parse_otel`、新增「回滚后原样复跑」一轮（P5 的复跑属于崩溃处置，本轮没有崩溃，复跑承担的是「注入实验未在产品侧留副作用」的证明）。

## 2. 第 6 目标的形状与被测面

`fuzz/fuzz_targets/parse_otel.rs` 与前五目标共用 `jpa_fuzz::drive()`，但**额外加了一条无门槛直达路**：`messages::decode_protobuf` / `json::signal_counts` / `json::decode_json_lenient` / `OtelParser::census` / `parse(strict)` 五次直喂。原因写在该文件头注释里，本文复述以免读者不去翻代码——OTLP **无魔数**，`detector::probe` 要求「键形状 + 必需标识回读」双门槛（`JPA-03-009 §18.2` 第 1 条），随机字节几乎不可能同时过这两关；只喂 `drive()` 的话 fuzz 全程在拒绝面打转，`wire.rs` 的分支覆盖率约等于 0，**得到的绿灯是假的**。第 2 条不是绕过生产路径：`lib.rs::decode` 是 `parse` 与 `census` 的唯一解码线，两条路调的是同一批函数。

被测面是 P6 Stage 3 交付的 `jpa-parser-otel`——本仓库第一段手写 protobuf wire 解码器（不引 `prost` / 不引 `opentelemetry-proto` / 不产 `build.rs`，⇒ 入口文档裁定 **O3** / 偏差 **D-93**），因此原本由第三方库承担的边界全部落在自己身上：

| 面 | 具体分支 | 护栏 |
|---|---|---|
| varint | 终止位缺失、跨 11 字节、`usize` 截断 | 11 字节上限显式拒绝 |
| length-delimited | 声明长度超文件尾 / 超上限 / 零长度 tag | `MAX_LEN = 16 MiB`（超限只报位置不预分配，`wire.rs::oversized_length_reports_limit_with_position` 钉住；与 `otlp-census.py` 同值） |
| 嵌套深度 | AnyValue 递归、未知字段嵌套 | `MAX_DEPTH = 64` |
| wire type | 6 / 7（protobuf 未定义）必须拒绝不得猜测 | 显式 Unsupported 计数 |
| 算术 | `usize` 加法溢出（release 关检查时**回绕**成合法小地址，比 panic 更危险） | checked/saturating 写法 |
| JSON 侧 | 非法 base64、长度不符的 hex id、`kind=99`、64 位整数的字符串/数字两形态、缺失字段不得默认 0 | 缺席 ≠ 零 |

## 3. 语料

| 目标 | 条数 | 体积 | 新增 |
|---|---|---|---|
| parse_jfr | 18 | 856 163 B | — |
| parse_gc_log | 18 | 571 445 B | — |
| parse_thread_dump | 19 | 210 731 B | —（P5 的 `18-deadlock-bare-quoted-colon.txt` 257 B 在位） |
| parse_profile | 22 | 150 410 B | — |
| parse_hprof | 20 | 241 834 B | — |
| **parse_otel** | **27** | **283 192 B** | P6 新段（Stage 3 随 `1fcb509` 入库） |
| 合计 | 97 → **124** | **2 313 775 B** | `seed-corpus.sh` 幂等重建；`fuzz/corpus/README.txt` 同步再生 `parse_otel（27）` |

`parse_otel` 27 条的构成（编号 00~26，全部 ≤64 KiB）：空输入与三份 JSON 空骨架（00~03）、JSON 非法面三件（04 非法 id / 05 类型错 / 06 越界）、GD-P25/GD-P28 JSON 双臂切片（07~09）、GD-P27 负样本（10）、GD-P26 protobuf 全量（11）、截断两档（12~13）、GD-P29 未知字段全量（14）、长度与 wire type 畸形（15~17）、11 字节 varint 与长度越界（18~19）、AnyValue 深度 200 / 20（20~21）、GD-P20 合成件（22）、**三条 foreign 反喂负例**（23 HPROF 头 / 24 JFR 头 / 25 thread-dump 文本）、通用嵌套 261 层（26）。

生成纪律未改：种子逐条写进 README 溯源清单、重复 sha 硬失败（脚本 `dups` 自检分支）。

## 4. 基线实跑（门槛：每目标 ≥120 s，沿用 P3 §10 / P4 / P5 口径）

统一命令（与 `scripts/quality-gate.sh` 的 `run_fuzz_smoke` 同一套 flag，只是时长用基线档）：

```
cargo +nightly fuzz run <target> fuzz/sessions/20261203-232350-p6-baseline/<target> -- \
  -max_len=65536 -timeout=60 -rss_limit_mb=4096 -max_total_time=130
```

| 目标 | INITED | 退出方式 | 末行 DONE | 实跑 |
|---|---|---|---|---|
| `parse_jfr` | #18 cov 1728 / corp 13·580Kb | `Done 1303 runs in 131 second(s)` | `#1303 DONE cov: 1831 ft: 3087 corp: 107/4159Kb lim: 65536 exec/s: 9 rss: 470Mb` | **147 s** ✓ |
| `parse_gc_log` | #18 cov 2290 / corp 17·558Kb | `Done 4413 runs in 131 second(s)` | `#4413 DONE cov: 2798 ft: 12820 corp: 718/18Mb lim: 65536 exec/s: 33 rss: 708Mb` | 132 s ✓ |
| `parse_thread_dump` | #19 cov 2471 / corp 17·188Kb | `Done 21879 runs in 131 second(s)` | `#21879 DONE cov: 3302 ft: 13648 corp: 1123/9906Kb lim: 18048 exec/s: 167 rss: 535Mb` | 133 s ✓ |
| `parse_profile` | #22 cov 1413 / corp 21·146Kb | `Done 14019 runs in 131 second(s)` | `#14019 DONE cov: 1473 ft: 5270 corp: 397/2352Kb lim: 65536 exec/s: 107 rss: 674Mb` | 132 s ✓ |
| `parse_hprof` | #21 cov 2300 / corp 20·236Kb | `Done 65028 runs in 131 second(s)` | `#65028 DONE cov: 2835 ft: 10192 corp: 887/10301Kb lim: 65536 exec/s: 496 rss: 604Mb` | 134 s ✓ |
| **`parse_otel`** | #27 cov 3242 / corp 25·265Kb | `Done 44741 runs in 131 second(s)` | `#44741 DONE cov: 3978 ft: 10919 corp: 995/16Mb lim: 65536 exec/s: 341 rss: 487Mb` | 133 s ✓ |

三处必须如实说明的读数：

1. **`parse_jfr` exec/s 掉到 9**（P5 是 16）：64 KiB 顶满后每次扫整个 chunk 的老问题（P3 §8.2 登记），本轮未改语料与 `max_len` 口径，130 s 内只跑了 1 303 次——该目标的探索强度仍是六目标最弱，属 §9 第 1 条。
2. **`parse_otel` 的 cov 起点 3242 显著高于其余目标**（3242 vs 1413~2471）：一条输入被喂进 **6 处**解码调用（`drive` 门面 + 五条直喂），PC 命中面自然宽。**不可**据此说「OTLP 面比 HPROF 面测得多」——它的 exec/s 341 里含同一字节的六次不同函数调用。
3. **`INITED` 的 corp 条数 ≤ 入库条数**（thread_dump 19→17、hprof 20→20、otel 27→25）：libFuzzer 按 feature 集合并等价种子，是正常现象不是丢件；入库计数以 `find fuzz/corpus/<t> -type f` 为准。

**cov 数字跨轮不可比**（fuzz 构建本身不确定 + P6 改了 parser-core 的 Trace IR 与 data-format 门面），本轮五个旧目标是**回归**不追增长。

## 5. 反证：零崩溃不等于预言机空转

照 P4 §5 / P5 §5 同一做法：不改产品代码，只在 `fuzz/src/lib.rs::drive()` 开头临时插入 `ORACLE-PROBE` 越界探针（`Vec::new()` 上按 `data.len()` 取索引，用 `std::hint::black_box` 绕过编译期 const 检查），拿 31 字节探针输入 `ORACLE-PROBE-above-should-panic` 跑 `-runs=100 -max_len=64`。**本轮探针打在 `parse_otel` 上**——理由与 P5 同构但对象更硬：新目标承载的是全仓库唯一的手写 wire 解码器，若预言机对它无效，§4 那行 `rc=0 / deadly=0` 就毫无意义。

| 观测点 | 实测 |
|---|---|
| 退出码 | **1**（`probe rc=1`） |
| panic 定位 | `thread '<unnamed>' (5438832) panicked at src/lib.rs:27:39:` |
| libFuzzer 判定 | `==98121== ERROR: libFuzzer: deadly signal` + `SUMMARY: libFuzzer: deadly signal` |
| 现场落盘 | `fuzz/artifacts/parse_otel/crash-e2705dd0335ec58f2c3a87f650de8eb2e56578ac`（**31 B**，逐字节等于探针输入） |
| 回滚 | `fuzz/src/lib.rs` 恢复后 `git diff --stat` **0 行**（`post lib.rs diff lines: 0`）；探针语料目录与 `fuzz/artifacts/parse_otel/` 已删除 |

一处跨轮一致性可作额外自证：本轮现场哈希 `crash-e2705dd0…` 与 **P5 §5 记录的哈希逐字符相同**（`crash-e2705dd0…`，31 B）——同一份探针字节 → 同一崩溃点 → 同一哈希，说明注入探针本身是可复现的实验件而不是偶然噪声。

⇒ panic 会被当 deadly signal 抓到、崩溃现场会进 artifacts。因此 §4 的「六目标零新现场」是有意义的负结果，不是「预言机没在工作」。

## 6. 崩溃闭环：本轮零新崩溃，闭环以「三件在位」证明

计划 §6.3 要求的闭环三件是「现场入库、种子入 `corpus/`、复跑零崩溃」。本轮**没有新崩溃**，所以三件不是新造一遍，而是核验既有闭环件仍在位且仍有效：

| 件 | 本轮核验方式 | 结果 |
|---|---|---|
| 现场（历史崩溃原件）在位 | `find fuzz/artifacts -type f` 前后快照做差集 | 6 → 6，**diff 0**（P3~P5 留下的 gc_log 2 / jfr 1 / thread_dump 3 共六份原件未被动过） |
| P5 崩溃种子在 `corpus/` 且参与重放 | `fuzz/corpus/parse_thread_dump/18-deadlock-bare-quoted-colon.txt`（257 B）随会话快照喂入，INITED #19 证实载入 | `Done 21879 runs in 131 second(s)`、`deadly=0`、rc=0 —— P5 基线轮正是在该目标崩的，本轮同种子重放不复发 |
| 注入实验无残留 | 回滚 `lib.rs` 后**原样**再跑一次 `parse_otel` 基线档（同一会话目录、同一 flag） | `Done 80121 runs in 131 second(s)`、实跑 132 s、**deadly=0**、rc=0；`artifacts final diff count=0` |

**未新增回归用例、未新增种子**——本轮无新崩溃可转写（P4 §6 同口径），把「零新件」写成「已闭环新增四件」就是造假。`crates/parser-otel/tests/fuzz_regressions.rs` 的 7 例是 Stage 3 依 golden `malformed_input_behaviors` 预先建的回归面，本轮只承担复跑。

## 7. `parse_otel` 加长复跑

| 轮次 | 时长 | 种子 | 执行数 | cov 轨迹 | 崩溃 | flag 自检 |
|---|---|---|---|---|---|---|
| 基线轮（§4） | 131 s | 时间种子 | 44 741 | 3242 → 3978（ft 5854 → 10919 / corp 25 → 995·16Mb） | 0 | `unrecognized` 0 |
| 加长轮 | **303 s** | **`-seed=20261203`（`INFO: Seed: 20261203` 证实生效）** | **145 864** | **3978 → 4218**（ft 10917 → 12701 / corp 785 → 1300·15533Kb / exec/s 484 / rss 695Mb） | 0 | `unrecognized` 0 |
| 回滚复跑轮 | 132 s | 时间种子（会话承接长轮 corp） | 80 121 | INITED 即 4218 / ft 12701 | 0 | — |

加长轮 INITED 起点 3978 等于基线轮终点，是同一会话目录累积语料的必然结果（不是「覆盖率倒退」的可疑信号）；同轮内 **+240 PC / 执行数 ×3.3** ⇒ 在当前 mutation 策略下**增长已明显趋缓**。这与 P4/P5 的「覆盖饱和是实测不是推测」同口径，**不是**「已充分 fuzz」的声明。

## 8. 覆盖率解读与不外推声明

| 声明 | 依据 |
|---|---|
| 六目标**全部有可复现基线**（cov/ft/corp 已锚定；`parse_otel` 另有 `-seed=20261203` 可复现加长轮） | §4 / §7 的 DONE 行 |
| **不能**说「OTLP 解码已充分 fuzz」 | 输入来源只有 POC-12 自产 OTLP 与构造件（⇒ 入口文档 **R-57 / D-96** 族：无真实 OTel SDK 导出件）；fuzz 变异探索的是 wire 层字节形态，接不到真实 SDK 的字段组合分布 |
| **不能**说「六目标 377 368 次执行 = 零崩溃 ⇒ 解析器无 panic」 | 零崩溃只在已探索的输入空间内成立，而该空间每轮都在被上一轮的修复扩大（P5 §6 的教训原样适用） |
| `JPA-09-003 §10.4` 六个重点面 | JFR ✓ / GC Log ✓ / Thread Dump ✓ / Profile ✓ / HPROF ✓ / **外部数据解码 ✓（本轮 `parse_otel` 接入，六面首次齐备）** |
| OTLP **Metrics / Logs** | 无独立被测物：`json::signal_counts` 与 `normalizer` 的 Unsupported 计数路径被同一目标覆盖，但计划 O4/D-92 明确本轮不解码其载荷（⇒ 清单「本轮没有做」段） |

## 9. 残留观察项（登记给下一轮）

1. **`parse_jfr` 探索强度**（exec/s 9，本轮 1 303 次）：要提升需从语料与 `-max_len` 两侧改，加时长解决不了（P3 §8.2 起登记，三轮未动）。
2. **`parse_thread_dump` 的 `lim` 停在 18 048 B**：该目标语料无 >18 KB 种子（P4 §9 第 3 条原样沿用），超长 dump 面仍未覆盖。
3. **`parse_otel` 单目标内六条路径的计数解释成本**：exec/s 与 cov 与前五目标不同量纲（§4 第 2 条），下轮若要做跨目标趋势对比，须先把「直达路」拆成独立目标或在日志里分行统计。
4. **长轮 rss 695 Mb / corp 1300 文件**是会话内产物（不入库）；入库语料仍以 `seed-corpus.sh` 的 27 条为准。会话目录本身约每轮翻倍，长期需要清理策略（当前手工保留最近一轮）。
5. **六目标串行总耗时 ≈ 30 min**（基线实跑合计 811 s + 注入 + 长轮 303 s + 复跑 132 s，另含每轮构建）；本轮按 P5 纪律**串行跑在门禁轮之前**，避免与 30 步门禁争 CPU 触发 `DEFERRED(env-load)`（⇒ 门禁轮重测纪律 PD-4 同族）。
