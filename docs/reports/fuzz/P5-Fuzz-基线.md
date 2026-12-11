# P5 Fuzz 基线（计划 §7.3，补齐 `JPA-09-003` §10.4 的 HPROF Parser 条目）

依据 P5 计划 §7.3：「`fuzz/fuzz_targets/parse_hprof.rs`（**第 5 目标**，照现有 4 个形状）+ `fuzz/seed-corpus.sh` 加 hprof 语料段 + `fuzz/corpus/hprof/`；`scripts/quality-gate.sh` 的 `FUZZ_TARGETS` 纳入第 5 目标；跑 nightly 基线写本文（HPROF 是二进制格式，损坏/截断/畸形是**最高价值面**，须含「受控注入 panic 反证预言机有效」，沿用 P4 §6.3 做法）」。结构逐节对齐 `P4-Fuzz-基线.md`，多出 **§6 崩溃处置**——本轮 fuzz 挖出了 P3 交付物的一条真实 panic 并已闭环（修复 + 回归用例 + 种子入库 + 复跑零崩溃），这是基线轮存在价值的直接证明。

原始会话件目录 `fuzz/sessions/20261203-091211-p5-baseline/` 与基线日志（`.scratch/p5-fuzz-baseline/`，一次性驱动件）**均不入库**（`.gitignore` 排除；与 P4 同口径，⇒ P4 清单 **PD-12**），本文逐字转录全部关键行作为可审面；`fuzz/sessions/` 下的语料快照是基线轮起点的只读副本，`fuzz/corpus/` 全程未被 libFuzzer 回写。

## 0. 结论速览

| 项 | 结果 |
|---|---|
| 目标数 | **5**（第 5 目标 `parse_hprof` 本轮接入；`FUZZ_TARGETS` 四 → 五） |
| 基线实跑 | 五目标各 `max_total_time=130`，实跑 131~146 s；**4 目标零崩溃**（jfr / gc_log / profile / hprof），`parse_thread_dump` **rc=1 崩溃 1 次**（⇒ §6，已闭环） |
| 第 5 目标读数 | `parse_hprof` **79 531 runs / 131 s**（exec/s ≈ 607，五目标最高——二进制短输入探索效率最高）；加长轮 **301 s / 193 687 runs / cov 2830 → 2898**（`-seed=20261203` 显式生效） |
| 真实崩溃 | **1 条**：`crates/parser-thread-dump/src/grammar.rs:1000` 死锁段切片 `[1..0]` panic（P3 交付物，三轮 fuzz 首次穿透到该分支）⇒ 修复 + 回归用例 `a_bare_quoted_colon_line_inside_a_deadlock_section_never_slices_backwards` + 种子 `18-deadlock-bare-quoted-colon.txt` 入库；**修复后复跑 131 s / 24 844 runs / 零崩溃（含原触发输入重放）** |
| 注入反证 | `ORACLE-PROBE` 探针 → rc=1 + `deadly signal` + 现场 31 B 逐字节等于探针输入；实验后回滚（`git diff fuzz/src/lib.rs` 前后均 **0 行**） |
| 语料 | 96 → **97 条 / 2 030 583 B**（jfr 18 / gc_log 18 / **thread_dump 18 → 19** / profile 22 / **hprof 20**） |
| 门禁接入 | `FUZZ_TARGETS` 已含 `parse_hprof`（P5 Stage 7.3 时接入，本轮基线验证的是同一份 flag 集） |

## 1. 前置核实

1. `cargo +nightly fuzz --version` 可用（nightly 工具链沿 P3/P4 配置，`fuzz/` 在 workspace `exclude` 名单里）。
2. 五个语料目录在跑前都存在（`parse_hprof` 20 条由 P5 Stage 0 的 `gen-synthetic-hprof.py` 合成件与 `POC-04` 的八份 malformed-* 变换而来，`fuzz/corpus/README.txt` 逐条带来源与 sha256/16）。
3. **跑前跑后 `fuzz/artifacts` 差集 = 1**：跑前已有 2 个历史现场（P3 的 `crash-c7b54a59…` 与第二轮的 `crash-2c75ab67…`），跑后新增的只有 §6 的 `crash-41eac479…`——其余四目标没有留下任何新现场。
4. 每份日志 `grep -c 'unrecognized flag'` **均为 0**（含 `-seed=20261203` 的加长轮——P4 §6 踩过的 `-rng_seed` 假 flag 坑本轮没有再踩）。

## 2. 第 5 目标的形状与被测面

`fuzz/fuzz_targets/parse_hprof.rs` 与既有四目标同形：共用 `jpa_fuzz::drive()`，同一份输入走 `detect → validate → parse`（lenient + strict 两种 `ParseOptions`）共四段，逐次重建 `Cursor`/`MemorySink` 防游标污染。被测面是 P5 Stage 3 交付的 `jpa-parser-hprof`：

- **Header / identifier size**（4/8 之外的值必须显式 Unsupported，不得静默默认）；
- **顶层记录分派**（UTF8 / LOAD_CLASS / HEAP_DUMP / 未定义 tag）；
- **堆段子记录循环**（INSTANCE_DUMP / OBJECT_ARRAY / PRIMITIVE_ARRAY / CLASS_DUMP / 未定义子 tag 只中止当前段不 desync 下一条顶层记录）；
- **两遍扫描**（类信息后置时的 field layout 补解析）与 **Root Table**（ROOT_JAVA_FRAME 等七类 + ROOT_UNKNOWN 拒绝）；
- **资源预算降级**（七个预算杠杆全接线，超限显式降级不用 `Ok` 掩盖）。

## 3. 语料

| 目标 | 条数 | 体积 | 新增 |
|---|---|---|---|
| parse_jfr | 18 | 856 163 B（会话快照实测） | — |
| parse_gc_log | 18 | 571 445 B | — |
| parse_thread_dump | 18 → **19** | 210 474 B + §6 种子 | **`18-deadlock-bare-quoted-colon.txt`** |
| parse_profile | 22 | 150 410 B | — |
| **parse_hprof** | **20** | 241 834 B | P5 新段（§7.4 十项 malformed 全覆盖 + GD-P10 头 64 KiB 两档 + 三条 detect 拒绝面） |
| 合计 | 96 → **97** | **2 030 583 B** | `seed-corpus.sh` 幂等重建（`fuzz/corpus/README.txt` 同步再生，`parse_thread_dump（19）`） |

生成纪律未改：种子全部 ≤ 64 KiB、来源逐条写进 README 溯源清单、重复 sha 硬失败（脚本自检 `dups` 分支）。

## 4. 基线实跑（门槛：每目标 ≥120 s，沿用 P3 §10）

统一命令（与 `scripts/quality-gate.sh` 的 `run_fuzz_smoke` 同一套 flag）：

```
cargo +nightly fuzz run <target> fuzz/sessions/20261203-091211-p5-baseline/<target> -- \
  -max_len=65536 -timeout=60 -rss_limit_mb=4096 -max_total_time=130
```

| 目标 | INITED | 退出方式 | 末行 / 末 pulse（DONE） | 实跑 |
|---|---|---|---|---|
| `parse_jfr` | cov 1728 / corp 12 | `Done 1330 runs in 131 second(s)` | `#32 pulse cov: 1739 ft: 2386 corp: 15/584Kb lim: 65536 exec/s: 16 rss: 77Mb` | 146 s ✓ |
| `parse_gc_log` | cov 2286 / corp 17 | `Done 3793 runs in 131 second(s)` | `#128 pulse cov: 2524 ft: 9226 corp: 90/2210Kb lim: 65536 exec/s: 64 rss: 488Mb` | 132 s ✓ |
| **`parse_thread_dump`** | cov 2453 / corp 16 | **rc=1**：`#10666 REDUCE` 后 `panicked at grammar.rs:1000:35` ⇒ §6 | `#512 pulse cov: 2905 ft: 9595 corp: 218/2378Kb lim: 18048 exec/s: 170 rss: 453Mb`（崩前） | 66 s（崩） |
| `parse_profile` | cov 1414 / corp 21 | `Done 13509 runs in 131 second(s)` | `#512 pulse cov: 1448 ft: 4324 corp: 138/828Kb lim: 65536 exec/s: 256 rss: 511Mb` | 132 s ✓ |
| **`parse_hprof`** | cov 2298 / corp 20 | `Done 79531 runs in 131 second(s)` | `#2048 pulse cov: 2616 ft: 8146 corp: 349/4544Kb lim: 65536 exec/s: 1024 rss: 521Mb` | 132 s ✓ |

与 P4 的两处必须如实分开的读数差异：`parse_profile` 的 exec 从 18 760 降到 13 509（P4 §6 已登记的两臂使 exec/s 减半 + 本轮语料 +64 KiB 级大种子）；`parse_hprof` 的 `exec/s ≈ 1024` 是五目标最高，原因是 HPROF 语料多为 ≤ 12 KB 的构造件，单次解析开销小。**cov 数字跨轮不可比**（fuzz 构建本身不确定 + P4→P5 改了 parser-core IR，本轮四旧目标是回归不追增长）。

## 5. 反证：零崩溃不等于预言机空转

照 P4 §5 同一做法：不改产品代码，只在 `fuzz/src/lib.rs::drive()` 开头临时插入 `ORACLE-PROBE` 越界探针，拿 31 字节探针输入（`ORACLE-PROBE-above-should-panic`）跑 `parse_hprof -runs=100 -max_len=64`：

| 观测点 | 实测 |
|---|---|
| 退出码 | **1** |
| panic 定位 | `thread '<unnamed>' panicked at src/lib.rs:27:39` |
| libFuzzer 判定 | `ERROR: libFuzzer: deadly signal` + `SUMMARY: libFuzzer: deadly signal` |
| 现场落盘 | `fuzz/artifacts/parse_hprof/crash-e2705dd0…`（**31 B**，逐字节等于探针输入） |
| 回滚 | `fuzz/src/lib.rs` 恢复后 `git diff` **0 行**；探针语料与 `artifacts/parse_hprof/` 已删除 |

⇒ panic 会被当 deadly signal 抓到、崩溃现场会进 artifacts。因此 §4 的「四目标零新现场」是有意义的负结果；同时本轮 §6 的真实崩溃恰好反向证明了同一件事：**预言机在真崩的时候确实抓得住**。

## 6. 崩溃处置：`grammar.rs` 死锁段切片 `[1..0]`（本轮唯一真发现，已闭环）

`parse_thread_dump` 在第 10 627 次执行时触发了 P3 交付物的真实 panic：

```
thread '<unnamed>' panicked at crates/parser-thread-dump/src/grammar.rs:1000:35:
byte range starts at 1 but ends at 0
```

**根因**：死锁段提取循环里，线程名声明行的切片写法是 `trimmed[1..trimmed.len() - 2]`，而判据只要求「以 `"` 开头、以 `":` 结尾」。当某一行**恰好是 `":` 两个字节**时（fuzz 变异把整行删得只剩引号和冒号），`1..len-2` 就是 `1..0`。真实 thread dump 写不出这种行——这正是 fuzz 存在的理由：三轮（P3 首轮 timeconv、P3 复跑未闭合 `[`、本轮死锁段切片）每一次都在前一轮修完之后才暴露新分支，印证 P3 登记过的推论「修了首轮崩溃不等于零崩溃」。

**闭环四件**（全部已执行并验证）：

| 件 | 内容 |
|---|---|
| 修复 | `grammar.rs` 切片改 `trimmed.get(1..trimmed.len().saturating_sub(2))`，`None` 时整行跳过；正常声明行（`"Thread-2":`）与空名（`"":`）行为不变 |
| 回归用例 | `crates/parser-thread-dump/tests/fuzz_regressions.rs` 新增 `a_bare_quoted_colon_line_inside_a_deadlock_section_never_slices_backwards`：完整 parse 两模式不 panic、死锁段仍产出、崩溃行后的参与者照常入账（该文件本轮 4 → **5** 例） |
| 种子入库 | `fuzz/corpus/parse_thread_dump/18-deadlock-bare-quoted-colon.txt`（257 B 最小化死锁段含 `":` 行），`seed-corpus.sh` 生成行与溯源注释同步；现场原件 `fuzz/artifacts/parse_thread_dump/crash-41eac479…` 不入库（`.gitignore`） |
| 复跑验证 | 修复后同一命令 + **同一会话语料重放**（含原触发输入）：`Done 24844 runs in 131 second(s)`，INITED cov 3231（与崩前语料对齐），**deadly=0**，rc=0，实跑 137 s |

`cargo test --offline -p jpa-parser-thread-dump` 全绿（lib 25 + fuzz_regressions 5 + lock_evidence 15），`clippy --all-targets` 无警告。

## 7. `parse_hprof` 加长复跑

| 轮次 | 时长 | 种子 | 执行数 | cov 轨迹 | 崩溃 | flag 自检 |
|---|---|---|---|---|---|---|
| 基线轮（§4） | 131 s | 时间种子 | 79 531 | 2298 → 2616 | 0 | `unrecognized` 0 |
| 加长轮 | **301 s** | **`-seed=20261203`（`INFO: Seed: 20261203` 证实生效）** | **193 687** | **2830 → 2898** / ft 11268 / corp 975·9274Kb | 0 | `unrecognized` 0 |

加长 170 s / 执行数 ×2.4，新覆盖仅 **+68 PC**（2616 附近的 pulse 与 INITED 差是语料重放顺序效应；同轮内 2830 → 2898 才是可比增量）⇒ 在当前 mutation 策略下**接近饱和**，这与 P4 §6 的「覆盖饱和是实测不是推测」同口径，不是「已充分 fuzz」的声明。

## 8. 覆盖率解读与不外推声明

| 声明 | 依据 |
|---|---|
| 五目标**全部有可复现基线**（cov/ft/corp 已锚定；`parse_hprof` 另有种子可复现加长轮） | §4 / §7 的 DONE 行 |
| **不能**说「HPROF 解析已充分 fuzz」 | 基线 131 s + 加长 301 s 的探索预算有限；POC-04 的八类 malformed 是定向负例（golden 层），fuzz 面的随机变异路径远宽于八类 |
| **不能**说「五目标共 268 万次执行 = 5 × 130 s 证明解析器无 panic」 | `parse_thread_dump` 本轮就崩了——「零崩溃」只在已探索的输入空间内成立，且该空间每轮都在被前一轮的修复扩大 |
| `JPA-09-003` §10.4 的六个重点面 | JFR ✓ / GC Log ✓ / Thread Dump ✓ / Profile ✓（P3~P4 逐轮接入）/ **HPROF ✓（本轮）**；外部数据解码（OTLP/Trace）仍未有被测物，属后续阶段 |

## 9. 残留观察项（登记给下一轮）

1. **`parse_jfr` exec/s 仍是个位数**（16）：64 KiB 顶满后每次扫整个 chunk 的老问题（P3 §8.2 登记），本轮未改口径；若下轮要提升 JFR 面探索强度，需从语料与 max_len 两侧改，不是加时长能解决的。
2. **`parse_thread_dump` 的 `lim` 停在 18 048 B**：该目标语料没有 18 KB 以上种子（P4 §9 第 3 条原样沿用），超长 dump 面仍未覆盖。
3. **崩溃现场处置的人力成本**：本轮从崩溃到闭环（读现场 → 定位 → 修复 → 回归用例 → 种子 → 复跑）约 40 分钟，全部发生在门禁轮**之前**——基线先跑、门禁后跑的顺序是对的；若 fuzz 深入门禁轮之后才崩，同样成本会撞上 28 步重跑（⇒ 门禁轮重测纪律 PD-4）。
4. `parse_hprof` 的 `corp: 975` 个文件是 libFuzzer 会话内产物（不入库）；入库语料仍以 `seed-corpus.sh` 的 20 条为准。
