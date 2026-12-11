# P3 Fuzz 基线（计划 §10）

> **一句话结论**：三个目标 `parse_jfr` / `parse_gc_log` / `parse_thread_dump` 全部走
> **libFuzzer + sanitizer 主路径**（计划 §10 的 proptest 降级路径**未启用**，因为主路径
> 成立）。首轮三目标**各命中 1 个真实崩溃**，但时限 flag 写错导致三目标都是被崩溃
> 提前终止而非跑满 130 s（⇒ §3.1）；按 §10「一律修 parser 或补边界」修根因的过程中又
> 挖出 **2 个同类溢出 + 1 个语义造假 + 1 个定位造假**，首次真止复跑再报 **2 个新崩溃**，
> 合计 **9 处处置**（§4.1 七处 + §4.3 两处），全部转写为 **14 条回归用例**，
> 且七处均做过**反证**：把修复退回，用例必须变红。最终复跑（§6）三目标各
> **132 s 时限触发、零新崩溃、`RUN_FUZZ_SMOKE_RC=0`** ⇒ 计划 §10 的 ≥120 s 门槛由
> **§6 而非首轮**满足。三个目标均未缩小、未放宽语义。

## 0. 结论速览

| 项 | 结果 | 证据 |
|---|---|---|
| 前置核实（cargo-fuzz / nightly / 依赖缓存） | 成立 ⇒ 走主路径，**不降级 proptest** | `cargo +nightly fuzz build` 退出码 0，产物 `fuzz/target/aarch64-apple-darwin/release/parse_*` |
| fuzz workspace | `fuzz/` 独立 workspace，根 `Cargo.toml` 已 `exclude = ["fuzz"]` ⇒ 不进主 workspace 的 §11 计数 | `fuzz/Cargo.toml`（含 `[package.metadata] cargo-fuzz = true`） |
| 入库语料 | **54 条种子**（三目标各 18），1 638 082 B，全部 ≤ 65 536 B | `fuzz/corpus/`（`README.txt` 为逐条溯源表）+ 生成器 `fuzz/seed-corpus.sh` |
| 首轮实跑 | 三目标串行共 **65 s**，**全部发现崩溃**（exit 77 = libFuzzer deadly signal）。但时限 flag 未生效 ⇒ 三目标都是**被崩溃提前终止**，没有一个跑满 130 s（⇒ §3.1） | `fuzz/artifacts/*/crash-*`（不入库）+ 本文 §3/§3.1 的现场尺寸、摘要与 mtime |
| 修复 | §4.1 的 5 处溢出/panic + 2 处边界，加上 §4.3 的 2 处字符边界 ⇒ **累计 9 处**，**未缩小目标** |  本文 §4.1 / §4.3 |
| 回归用例 | **14 条**（parser-core 5 / parser-jfr 3 / parser-thread-dump 4 / parser-gc-log 2） | 三个 `crates/*/tests/fuzz_regressions.rs` + `crates/parser-gc-log/src/tests.rs`（⇒ §5） |
| 反证有效 | **七处逐个退回均变红**，panic 行号与 fuzz 现场一致 | 本文 §4.2 / §4.3 |
| 修复后复跑 | 三目标各 **132 s（时限触发退出）**，执行数 972 / 2 661 / 19 519，**新增崩溃 0 个**，`RUN_FUZZ_SMOKE_RC=0` | `docs/reports/fuzz/P3-Fuzz-复跑证据.txt`（⇒ §6） |
| 门禁 | 新增步骤 `20-fuzz-smoke`，默认 `SKIPPED(需 --fuzz)` 留痕 | `scripts/quality-gate.sh`（用法行、步骤清单、`run_fuzz_smoke()`、调用点） |

## 1. 前置核实与环境事实（决定走哪条路径）

计划 §10 明写「降级路径须**实跑后**才决定用哪条，不预先假定」。核实结果：

| 项 | 实测值 | 来源 |
|---|---|---|
| `cargo-fuzz` | 0.13.1 | `cargo fuzz --version` |
| nightly 工具链 | `rustc 1.97.0-nightly (cb40c25f6 2026-05-04)` | `rustc +nightly --version` |
| `libfuzzer-sys` | 0.4.13 | `fuzz/Cargo.lock` |
| `arbitrary` | 1.5.0 | `fuzz/Cargo.lock` |
| sanitizer 可链接 | 是（`--release` 带 `-fsanitize=fuzzer-no-link,address,undefined-coef` 的产物已生成） | `cargo +nightly fuzz build` 退出码 0 |

⇒ **主路径成立，proptest 分支不开**。本轮全部结论都建立在「真实 libFuzzer + ASan」上。

### 1.1 两个「cargo 能过、cargo-fuzz 不能过」的拦路问题

这一节是本基线里最容易复发的一项，所以逐条写清：

1. **根 `Cargo.toml` 的 `toml = { ... }` 写成多行内联表**。TOML 1.0 明确禁止内联表
   跨行；`cargo` 用的 `toml_edit` 容错通过，所以 `cargo test` 一直全绿，而
   cargo-fuzz 0.13.1 依赖的旧 `toml` crate 严格按规范解析，直接报
   `expected a table key, found a newline at line 57 column 9`。已改成单行内联表并在
   该行上方留了根因注释——**这不是风格问题，是格式规范的硬约束**。
2. **`fuzz/Cargo.toml` 缺 `[package.metadata] cargo-fuzz = true`**。cargo-fuzz 靠这个
   标记识别 fuzz workspace，缺失时报
   `manifest does not look like a cargo-fuzz manifest`。

另外两条操作口径：

- `cargo fuzz` **没有** `--offline` 参数，离线一律用环境变量
  `CARGO_NET_OFFLINE=true`（计划 §13 的「无网络」不变量）。
- `fuzz/Cargo.lock` 需要版本化（fuzz 依赖版本也是基线的一部分），但根 `.gitignore`
  全局忽略了 `Cargo.lock`，故加了 `!fuzz/Cargo.lock` 例外。

## 2. 三目标与入库语料

### 2.1 目标 → 被测入口

| 目标 | 被测入口 | 覆盖面 |
|---|---|---|
| `parse_jfr` | `JfrParser::parse`（自研 record 解码主路径 + 交叉校验） | chunk 头/常量池/metadata/事件/sequence |
| `parse_gc_log` | `GcLogParser::parse`（版本识别 + 归一化 + `UnparsedLine` 记账） | 不同收集器的时间戳、区间、堆账等字段 |
| `parse_thread_dump` | `ThreadDumpParser::parse`（快照切分 + 锁四元组 + 死锁候选） | 线程头、锁行、死锁段、元数据行 |

三者的 fuzz harness 都把「解析器返回 `Err`」当作**正常结果**（伪输入被拒绝不是崩溃），
只有 panic / sanitizer 报错 / 超时 / OOM 才算发现。这是 fuzz 目标最常见的误设点，
所以在这里写明。

### 2.2 语料（54 条，全部 ≤ 64 KiB）

| 目标 | 种子数 | 字节合计 |
|---|---|---|
| `parse_jfr` | 18 | 856 163 |
| `parse_gc_log` | 18 | 571 445 |
| `parse_thread_dump` | 18 | 210 474 |
| **合计** | **54** | **1 638 082** |

- **口径**（与计划 §10「种子 = GD-S 真实样本 + P2 已有损坏/截断负例」一致）：来源只有
  两类，`tests/fixtures/**/GD-*`（真实采集）与 `poc/poc-03-jfr/corpora/C-01~C-18`
  （P2 已入库的损坏/截断负例）。**没有手工编造的伪样本**。
- **为什么必须切片**：真实夹具是 255 KB~4.3 MB，而 libFuzzer 会把大于 `-max_len`
  的种子直接丢弃——不切片的话「18 条种子」实际是 0 条。统一 `head -c 65536`，
  并且切片后必须仍保留被破坏的字段。
- **可复现**：`bash fuzz/seed-corpus.sh` 重跑即重建（不累积历史种子）；脚本自带两道
  守卫：**任何种子超 64 KiB 直接 `die`**、**同目标内字节相同的种子直接 `die`**。
  `fuzz/corpus/README.txt` 是逐条溯源表（种子名 / 字节 / sha256 前 16 位 / 来源与变换）。
- README 放在 `fuzz/corpus/` 这一层而**不是每个目标目录里**：libFuzzer 会把目标目录下
  每个文件都当种子喂给解析器，README 放进去会污染覆盖率统计。

### 2.3 两道守卫各抓到一条假种子（这是它们存在的理由）

1. `13-flip-mid`（原样取自 C-13）与 `04-gd001` **逐字节相同**：C-13 的位翻转点在偏移
   390 980，切成前 64 KiB 之后翻转点被切掉了。`cmp -l` 核实后改成「GD-001 前 65 536
   字节 + 自己在偏移 20 000 覆写 `0xFF`」——把破坏点放进切片窗口内。
2. `10-held-by-no-number` 与 `01-gds06-jcmd` 相同，根因是**全仓真实夹具里根本没有
   JDK 8 内联 `held by thread N` 写法**（`grep -rln "held by thread" tests/fixtures/`
   结果为空）。 Temurin 21 的死锁段只用 `which is held by "name"`。于是把 10 改成
   「删掉 GD-S07 死锁段的 holder 名字」，另加 16（给 GD-S06 四条 `- waiting to lock`
   行末尾拼 JDK 8 形态的 ` held by thread 37`）与 17（同法但不带数字）。
   **这两条是按行改写得到的构造样本，不是现成样本**，README.txt 里就是这么标注的。

> 若没有去重守卫，报告写「每目标 18 个种子」而其中一个是另一个的副本，就是虚增覆盖度。

## 3. 首轮实跑：三目标全部找到崩溃

命令（三目标串行，语料先复制到 `fuzz/sessions/20261201-164107/` 以保持入库种子纯净）：

```
cargo +nightly fuzz run <target> fuzz/sessions/<stamp>/<target> -- \
  -max_len=65536 -timeout=60 -rss_limit_mb=4096 -duration=130 \
  -artifact_prefix=fuzz/artifacts/<target>/
```

> 上面这条命令里的 `-duration=130` **是不生效的**，见 §3.1。这里原样保留首轮实际用过的
> 参数，是为了让「报告曾经怎么写错」也能被复核。

| 目标 | 退出码 | 崩溃时的最后进度 | panic 位置（修复前） | 现场 |
|---|---|---|---|---|
| `parse_jfr` | 1（libFuzzer 77） | `#645 NEW cov: 1823 ft: 3172 corp: 82/3102Kb exec/s: 11 rss: 425Mb` | `parser-jfr/src/chunk.rs:250:18` attempt to add with overflow | `crash-4e94627f…`，27 630 B，sha256/16 `c7c1643e2136ba68` |
| `parse_gc_log` | 1 | `#18 INITED cov: 2282 ft: 6457 corp: 17/558Kb exec/s: 0 rss: 305Mb` | `parser-core/src/timeconv.rs:185:9` attempt to multiply with overflow | `crash-788e7e70…`，65 536 B，sha256/16 `b6bd5d36c712178d` |
| `parse_thread_dump` | 1 | `#565 NEW cov: 2886 ft: 9719 corp: 247/2636Kb lim: 18048 exec/s: 188 rss: 458Mb` | `parser-core/src/timeconv.rs:76:24` attempt to subtract with overflow | `crash-c7b54a59…`，66 B，sha256/16 `21de6d55bdfc6ae5` |

两点必须写进基线，否则数字会被误读：

- **`parse_gc_log` 是在装载种子阶段（`INITED`，第 18 条）就崩的**——说明 P2 留下的
  损坏负例本身已经足够毒，但也意味着该目标首轮的有效探索时间几乎为 0。它的第一个
  有意义基线是 §6 的复跑，而不是首轮。
- **`parse_jfr` 的 `exec/s` 只有 10~11**：输入被 `-max_len=65536` 顶满，而解析器要扫
  整个 chunk。130 s 只能跑到 ~3 400 次 exec，覆盖率（`cov` 1 891 / `ft` 3 558）远低于
  小输入目标。这是**诚实的体量结论**，不是「跑得不够久」的遮掩：下一轮要用
  `-runs=N` 或分档 `max_len`（小输入跑深度、大输入跑宽度）才能给出有意义的覆盖率。
- 崩溃现场文件名里的哈希是 libFuzzer 算的 **SHA1**，上表的 `sha256/16` 是
  `shasum -a 256` 取前 16 位——两者不同源，不要当同一个数核对。

### 3.1 首轮**没有**跑够时长：`-duration` 不被这个 libFuzzer 构建识别

本节是自查本轮交付时发现的，属于**报告口径错误**而不是解析器缺陷，但它直接决定
「计划 §10 的每目标 ≥120 s 门槛由谁满足」，所以必须写清：

1. 复跑日志第 15 行是 `WARNING: unrecognized flag '-duration=130'; use -help=1 to list all flags`，
   首轮三份日志（`/tmp/fuzzrun-<target>.log`）各有且仅有 1 行同样的告警。libFuzzer 对
   不认识的 flag **只告警不报错**，然后照旧无限跑下去。
2. 三目标之所以退出了，是因为它们都崩了。崩溃现场文件的 mtime 给出口径：会话目录建于
   **16:41:07**，`crash-*` 分别写在 **16:42:05 / 16:42:07 / 16:42:12** ⇒ 串行总时长 65 s，
   单目标分别约 **58 s / 2 s / 5 s**，与各自最后一行进度的算术一致
   （`parse_jfr` 645 exec ÷ 11 exec/s ≈ 59 s；`parse_gc_log` 停在 `#18 INITED` = 还在装载种子；
   `parse_thread_dump` 565 exec ÷ 188 exec/s ≈ 3 s）。
3. `-help=1` 列出的时限类 flag 是 **`max_total_time`**（另有 `runs`、`timeout`），没有
   `duration`。所以 `scripts/quality-gate.sh` 的 `run_fuzz_smoke()` 已改用
   `-max_total_time`，并加了两道自检（⇒ §7）：日志里出现 `unrecognized flag` 直接判红；
   实跑秒数小于要求秒数（且不是崩溃导致）也判红——否则「跑了 130 s」这句话永远可以是假的。

⇒ **结论**：计划 §10「每目标 ≥120 s」这一条**由 §6 的修复后复跑满足**，首轮只是
「三目标都命中崩溃」的定性证据。首轮的覆盖率数字（`cov` 1 891 等）不能当基线用。

## 4. 修复清单与反证

### 4.1 五处溢出 + 两处边界

| # | 位置 | 根因 | 修复 | 性质 |
|---|---|---|---|---|
| 1 | `parser-core/src/timeconv.rs` 的 `digit` 闭包 | `is_ascii_digit().then_some(bytes[i] - b'0')`：**`then_some` 的实参是先求值的普通表达式**，非数字字节上照样做 u8 减法 ⇒ 空格/`$`（< `0x30`）下溢 panic | 改成 `match bytes.get(i) { Some(&b) if b.is_ascii_digit() => Some(i64::from(b - b'0')), _ => None }` | 崩溃（两个目标共用） |
| 2 | 同文件的 epoch 换算 | 原式整段是普通算术：四位年份 > 2262 时「秒 × 1e9」超出 `i64` 纳秒上限（上界 9 223 372 036 s = 2262-04-11T23:47:16Z，下界约 1677-09-21）；release 下**不 panic 而是回绕成一个 1970 年代的时间** | 全式改 `and_then` + 六段 `checked_mul/checked_add/checked_sub`；算不出时 `epoch_ns = None`，调用方仍可用 `explicit_zone` 区分「时区未知」与「年份不可表示」 | 崩溃 + 静默算错 |
| 3 | `parser-jfr/src/chunk.rs` 的三处绝对偏移换算（+ `native/decode.rs:416`） | chunk 头里的 `chunkSize`/`constantPoolOffset`/`metadataOffset` 是文件内可读的 u64（最大 1.8e19），`as usize` 截断后再与 `absolute_start` **相加**：debug 下 panic，release 下**回绕成文件内的小地址，把越界读伪装成合法偏移** | 新增 `ChunkHeader::saturating_abs(offset)`（饱和 ⇒ 结果必然 > `file_size` ⇒ 调用方越界判定自然成立），替换 `absolute_end/absolute_cp/absolute_md` 与扫描器共 4 处 + `decode.rs` 1 处 | 崩溃 + 静默越界读 |
| 4 | `parser-jfr/src/chunk.rs:779` 严格视图的 `declared_end = offset as u64 + chunk_size` | 与 #3 同族但在**另一条视图**（`scan_chunks`，不是 `scan_chunks_recovering`）——fuzz 首轮没走到，是转写回归用例时暴露的 | 改 `(offset as u64).saturating_add(chunk_size)` | 崩溃（同类漏网） |
| 5 | `parser-core/src/sink.rs` 的 `ParsedBatch::push`：`offset + byte_length` | `byte_length` 直接取自解析器给的 chunk 声明大小（#3 的 `u64::MAX`）⇒ 四个解析器共用的汇聚点在一条脏定位上 panic | 改 `offset.saturating_add(length)`。汇聚点不得因上游一条脏数据而崩 | 崩溃（同类漏网） |
| 6 | `parser-thread-dump/src/detector.rs` 的元数据识别 | 修完 #1/#2 后，畸形时刻行 `2026-12-01 $0:44:27` 过不了 `looks_like_timestamp`，却正好符合 `key:value` 形状 ⇒ 被登记成 `VM_METADATA(name="2026-12-01 $0", value="44:27")`：**一行残缺时间戳被重新解释成「JVM 自述元数据」**，比丢行更难发现 | 新增 `starts_with_date_shape()`，日期形状的行一律不按元数据收，回落 `other_lines` → `LOG_LINE` 原文保留 | **语义造假**（非 panic） |
| 7 | `parser-jfr/src/normalizer.rs:247`、`native/records.rs:176` 的定位长度 | 把声明 `chunk_size` 原样写进 `SourceReference::byte_length`：`truncated` 为真时这个长度越过文件尾，下游按越界区间取数（也正是 #5 的输入源） | `truncated` 时 `byte_length = None`——「覆盖范围未知」显式化，不编一个假边界 | **定位造假** |

**没有做的收紧（有意为之）**：`hour < 24`、`minute < 60` 之类的值域收紧不属于崩溃
修复，会改变既有解析结论的口径，记进 §8 残留观察项而不是顺手塞进本轮。

### 4.2 反证：每处修复退回都必须变红

回归用例如果修完就绿，不能证明它钉住了什么。五处逐个退回（`git checkout -- <file>`
取索引里的修复前内容；#3 保留函数名只把函数体退回 `as usize` 相加，以免「编译失败」
冒充「测试变红」）：

| 退回项 | 变红的用例 | 实测 panic 位置 | 与 fuzz 现场是否同一行 |
|---|---|---|---|
| #1 + #2（`timeconv.rs` 全文件） | `non_ascii_digit_time_fields_reject_without_underflow`、`epoch_ns_is_absent_when_nanoseconds_cannot_hold_the_year`、`assumed_offset_far_future_year_is_also_unrepresentable`（3 红 1 绿） | `timeconv.rs:76:24` subtract overflow、`timeconv.rs:185:9` multiply overflow | **是**（与 §3 的两个崩溃现场逐字相同） |
| #6（`detector.rs`，#1 已恢复） | `malformed_date_line_from_fuzz_does_not_panic_the_snapshot_split` | 断言红：`left: ["2026-12-01 $0", "pid"]`，`right: ["pid"]` | —（这一项不是 panic，正是「造假」本身） |
| #3（`chunk.rs` 函数体） | `u64_max_offsets_at_nonzero_chunk_start_saturate_instead_of_wrapping`、`scan_chunks_recovering_reports_instead_of_panicking`、`full_parse_of_max_offset_chunk_survives_both_modes`（3 红） | `chunk.rs:245:9` add overflow；第三条进一步暴露 `chunk.rs:779:28` ⇒ 直接引出 #4 | 是（同一族同一表达式形态） |
| #5（`sink.rs` 一行） | `batch_span_survives_a_huge_declared_byte_length` | `sink.rs:106:23` add overflow | —（转写期新发现） |

**反证自身也抓到过一次假绿**：`parser-jfr` 的夹具最初把越界头放在**偏移 0**，
`0 + usize::MAX` 在 64 位 `usize` 上根本不溢出，三条断言在退回修复后仍全绿。
实测崩溃现场 27 630 字节的结构是两个 chunk 头（魔数在偏移 0 与 18 533），
故夹具改成**两段式、越界头落在非零起点**，并在用例注释里写明这个坑。
没有反证，这条用例会在仓库里以「已覆盖 JFR 越界偏移」的名义一直绿下去。

### 4.3 复跑又扫出两处：修一处崩另一处（同一个字符边界家族）

§3.1 那次把 `-duration` 改成 `-max_total_time` 后首次真止复跑（会话
`fuzz/sessions/20261201-173013/`）的结果不是三目标全绿，而是：`parse_jfr` 干净跑完
131 s（1 411 runs），但另外两个目标**各报一个新崩溃**（现场尺寸 9 136 B /
10 727 B，入库摘要里有哈希名）。这两个位置与 §4.1 不同源，属于「真实录制能跑、
fuzz 输入才暴露」的那类：

| # | 现场 | 根因 | 修复 | 为何不是碰巧 |
|---|---|---|---|---|
| 8 | `parser-gc-log/src/grammar.rs:240:42`：`start byte index 29 is not a char boundary; it is inside …` | `take_usage` 用 `after_token.len()` 当消耗量，而 `after_token` 是 `after_head` 的**后缀**（`tail_size_token` 从尾部反向扫）——字节长不等于结束偏移 ⇒ cursor 落回已读字节，并卡进多字节字符中间 | 改用 `token_end = after_head.trim_end().len()`；另在 `collect_usages` 加两道钳制（cursor 向右、label_end 向左逐字节找边界），注释里写明钳制是**防御性不变式**而非主修复 | 真实 GC 日志的箭头后只会是空格+数字，后缀长度恰好等于偏移，所以 GD-S/GD-V 全部样本都能跑过——只有多字节 junk 才暴露 |
| 9 | `parser-thread-dump/src/grammar.rs:298:33`：`byte range starts at 239 but ends at 238` | 未闭合 `[` 时旧代码把行尾当右括号（`close = bytes.len() - 1`）；`[` 正好是最后一个字节就得到反向区间 panic | 只有**真的找到 `]`** 才当 bracket token，否则落到普通 token 分支进 `description` | 同一处写法还藏着第二个缺陷：假边界会把截断内容（`[0x000000016b8f2000`）当栈地址收下来，**凭空产出少一位的 `stack_address`**——即 §14.1 禁止的造数。新用例同时钉住「不崩」与「不造假」两条 |

两处各自反证：备份到 `/tmp/rev2` 后 `git checkout --`（状态 `AM`，索引内容即修复前），
新增的 4 条用例分别红在 `grammar.rs:240:42`（gc-log，`index 12 … inside '中' (bytes 11..14)`）
与 `grammar.rs:298:33`（thread-dump，`starts at 29 but ends at 28`），恢复后 28 passed。

**反证这一轮又拓出一个假绿**：`parser-gc-log` 的端到端用例最初用
`1M-> 中2M(4M) 1.556ms`，退回修复后仍然是绿的——因为有容量括号时 `tail.find('(')`
会走精确偏移，碰不到 `token_end` 这条路。把夹具改成**无容量括号、数值落在行尾**的
`1M-> 中2M` 才真正复现 panic。因此该用例里写了一行注释说明为什么不能带括号——
否则下一轮谁把它“补全”成更真实的行，保护就静默失效了。

## 5. 回归用例落点（14 条）

计划 §10 要求崩溃「转写回归」，落点是 `crates/*/tests/`——不是把 crash 文件塞进仓库：
`fuzz/artifacts/` 明确不入库（体积大、且只对该次构建有意义），**转写件才是长期证据**。

| crate | 文件 | 用例名 | 钉住 |
|---|---|---|---|
| `parser-core` | `tests/fuzz_regressions.rs` | `non_ascii_digit_time_fields_reject_without_underflow` | #1 |
| | | `valid_timestamp_still_resolves_after_the_overflow_fix` | 防止「为了不崩一律返回 `None`」 |
| | | `epoch_ns_is_absent_when_nanoseconds_cannot_hold_the_year` | #2（含上界 `2262-04-11T23:47:16Z` 仍可读） |
| | | `assumed_offset_far_future_year_is_also_unrepresentable` | #2 的「无显式时区 + 调用方假定偏移」路径 |
| | | `batch_span_survives_a_huge_declared_byte_length` | #5 |
| `parser-jfr` | `tests/fuzz_regressions.rs` | `u64_max_offsets_at_nonzero_chunk_start_saturate_instead_of_wrapping` | #3（含「非零起点」这个坑的断言） |
| | | `scan_chunks_recovering_reports_instead_of_panicking` | #3 + #4 的恢复视图（要求 `SizeMismatch` + `NoMetadata` 且两段都扫出） |
| | | `full_parse_of_max_offset_chunk_survives_both_modes` | #4（严格视图，lenient/strict 双模） |
| `parser-thread-dump` | `tests/fuzz_regressions.rs` | `malformed_date_line_from_fuzz_does_not_panic_the_snapshot_split` | #1 + #6 + #7 的读不出时刻不填充 |
| | | `malformed_date_line_does_not_swallow_the_rest_of_the_dump` | 一行脏数据不得吃掉整份快照（双模式） |
| | | `unterminated_bracket_in_thread_header_neither_panics_nor_fabricates` | #8/#9 中的 **#9**（未闭合 `[` 不 panic 且不造截断地址） |
| | | `unterminated_bracket_survives_the_full_parse_in_both_modes` | #9 走完整入口（`Parser::validate` → `ThreadHeader::parse`） |
| `parser-gc-log` | `src/tests.rs`（单元 + 端到端各一条，故不在 `tests/` 下） | `usage_scan_never_stops_inside_a_multibyte_char` | **#8** 的消耗口径（含 5 种 junk 形态循环） |
| | | `a_full_line_with_junk_after_the_arrow_still_parses_end_to_end` | #8 的整行路径（夹具行必须无容量括号，见 §4.3） |

崩溃输入若是文本（66 字节的 thread dump）就**逐字节原样转写**；若是结构损坏
（JFR 头字段）则转写**不变式**——fuzz 还会再生成同类输入，钉死某一条字节没有意义。

## 6. 修复后复跑（门槛 ≥120 s 由本轮满足）

**同一套 `-max_total_time=130` 的命令、同一份 54 条入库种子**，会话目录
`fuzz/sessions/20261201-173839/`（该目录被 `.gitignore` 排除，故可入库摘要落
`docs/reports/fuzz/P3-Fuzz-复跑证据.txt`，本文数字全部出自该摘要）。

| 目标 | 退出方式 | 执行数 | 末次进度行给出的覆盖 | 实跑秒数 |
|---|---|---|---|---|
| `parse_jfr` | `Done 972 runs in 131 second(s)` = 时限触发 | 972 | `cov: 1858 / ft: 3100 / corp: 99·3999Kb / exec/s 7 / rss 404Mb` | 132 s ✓ |
| `parse_gc_log` | `Done 2661 runs in 131 second(s)` | 2 661 | `cov: 2748 / ft: 12405 / corp: 611·16Mb / exec/s 20 / rss 647Mb` | 132 s ✓ |
| `parse_thread_dump` | `Done 19519 runs in 131 second(s)` | 19 519 | `cov: 3281 / ft: 13542 / corp: 1096·10423Kb / exec/s 149 / rss 538Mb` | 132 s ✓ |

三目标各自的判定行都是 `✓ <target> 实跑 132 s（时限触发退出）`，驱动侧汇总
`Done: 54 个入库种子喂三目标各 130 s（时限由 -max_total_time 触发），新增崩溃 0 个`，
**`RUN_FUZZ_SMOKE_RC=0`**。

门槛逐条对账（计划 §10）：

| 要求 | 本轮证据 | 判定 |
|---|---|---|
| 主路径（libFuzzer + sanitizer），不预先降级 | `cargo +nightly fuzz build` 退出 0；三目标都是 `cargo fuzz run` | ✓ |
| 每目标 ≥120 s | 132 s ×3，且**退出原因是时限**而非崩溃（`Done ... in 131 second(s)` 行） | ✓ |
| 时限 flag 真的生效 | 三份日志 `unrecognized flag` 命中数均为 **0**（§3.1 那道自检） | ✓ |
| 崩溃判定不只看退出码 | 跑前跑后 `find fuzz/artifacts -type f` 差集 = 空；三份日志里 `deadly signal / panicked at / runtime error / AddressSanitizer` 命中数均为 **0** | ✓ |
| 发现崩溃一律修 parser、不缩小目标 | 累计 **9 处处置**（§4.1 七处 + §4.3 两处），目标输入上限/语义均未放宽（§8.2 只记效率不改口径） | ✓ |
| 崩溃转写回归用例 | **14 条**（§5），七处退回全部变红（§4.2 + §4.3） | ✓ |

两点必须写清，否则这张表会被读得比实际更强：

1. **覆盖率仍然只能算「有基线了」，不能算「够高」**。`parse_jfr` 131 s 只跑到 972 次
   执行（`exec/s 7`），比首轮的 ~645 次并没有量级差别——瓶颈是 `-max_len=65536` 顶满
   后每次都要扫整个 chunk。该目标下一轮要按 §8.2 分档重跑，本文的 `cov 1858` 只是
   「同参数同语料可复现」的锚点，不是「JFR 解码已充分 fuzz」的证据。
2. **复跑用的是包含 §4.3 两处修复的构建**；复跑之后本轮对 `crates/` 的改动只有
   rustfmt 的换行调整（无逻辑变化）。用例计数与三色复验见
   `docs/reports/evidence/POST-DOCS-VERIFY-P3B456F.txt`（1 403 passed / 74 目标 / 3 ignored）。

## 7. 门禁接入：`20-fuzz-smoke`

`scripts/quality-gate.sh` 新增一步，默认**不跑**：

| 开关 | 语义 |
|---|---|
| `--fuzz` | 启用 `20-fuzz-smoke`（`cargo +nightly fuzz build` + 三目标各跑 `--fuzz-seconds` 秒） |
| `--fuzz-seconds N` | 单目标时长（传给 `-max_total_time`），默认 30；**基线轮用 ≥120**（计划 §10 的门槛）|

判定与纪律：

- 退出码 `0` = 三目标跑完且**没有新崩溃**；`1` = 构建失败或任一新崩溃；
  `3` = 前置不成立（缺 cargo-fuzz 或缺 `fuzz/corpus/<target>`），**不假装绿、也不
  降级成 proptest**（§10 的降级路径只在主路径不成立时才开）。
- 不跑时 summary.txt 写 `20-fuzz-smoke=SKIPPED(需 --fuzz)`，与 `13-baseline` 同纪律
  ——跳过必须可见。
- 为什么默认不跑：一轮完整基线是 sanitizer 构建 + 三目标 × ≥120 s（本机 `parse_jfr`
  单目标就要 5 分钟以上），而门禁轮要能随时重跑。
- 崩溃判定不只看退出码：跑前跑后各取一次 `find fuzz/artifacts -type f` 的集合，
  **用差集**报告本轮新增现场，避免历史 artifact 让每一步都恒红。
- 语料一律从 `fuzz/corpus/` 复制到 `fuzz/sessions/<stamp>/` 再喂：libFuzzer 会把新
  覆盖的输入写回传入的目录，直接在 `fuzz/corpus/` 上跑会把入库种子变成不可复现的
  机器产物（那目录的内容由 `fuzz/seed-corpus.sh` 唯一决定）。
- 该步排在 `15-redact-scan` **之前**：fuzz 日志里带绝对路径，也要进脱敏自检范围。
- **不只信退出码**：每个目标的输出落在 `fuzz/sessions/<stamp>/<target>.fuzz-log`，跑完
  后做两项自检——① 日志里出现 `unrecognized flag` 就判红（时限 flag 写错时 libFuzzer
  只告警不报错，会让这一步变成无限跑或提前退，⇒ §3.1）；② 用 `date +%s` 差量测到的
  实跑秒数 < `--fuzz-seconds` 且不是崩溃导致，也判红。“报了一个时长”与“真跑了那么久”
  必须是两件事分别证明。

## 8. 残留观察项（登记给下一轮，不在本轮顺手做）

1. **时间字段的值域**仍未收紧（`hour=24`、`month=0` 之类结构合法但语义荒谬的输入仍会
   产出结果）。这是行为口径变更，需要与 `JPA-02-011` 的时间语义条款对齐后单独做。
2. **`parse_jfr` 的探索效率**：复跑实测 `exec/s 7`，131 s 只跑到 **972 次**执行（§6）。下一轮改用
   `-runs` 预算或小/大输入分档，否则「覆盖率」这个词在这个目标上没有可比性。
3. ~~**`gc_log` 与 `thread_dump` 的有效基线从复跑那一次才算开始**~~ —— 已闭合：§6 就是
   那一次复跑，两个目标分别拿到 2 661 / 19 519 runs 且零崩溃。首轮（§3）降为
   「命中定性证据」。
4. **未 fuzz 的路径**：`parse_heap_dump` / OTLP / Profile 三类的解析器本轮不存在或不进门禁
   （属 P4~P6），因此本基线**只覆盖三条链路**，不得外推成「解析层已 fuzz 过」。
5. 风险联动：本基线对 nightly 与 sanitizer 的可用性有硬依赖，已在
   `JPA-P0-技术风险登记表.md` 以 **R-39** 登记（计划 §12 原本把这项风险排在 R-34，
   但 R-31~R-35 已被 Stage A 用给别的主题，按清单 D-42 换号为 R-36~R-40）；
   `--fuzz` 在 CI 里默认不跑正是该风险的缓解措施（不是消除）。
