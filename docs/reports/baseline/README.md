# JPA 性能基线（Stage A §5）

采集时间：2026-11-29（UTC 03:01 / 03:06 两轮）　环境：Darwin 25.6.0 arm64 / 8 核 / 16 GiB / rustc 1.99.1

## 1. 这份东西是什么、不是什么

是**现状快照**：P1 收口时这套代码在开发机上到底多快、多大、多少内存。
**不是门禁**：`scripts/quality-gate.sh` 的 01~11 步只回答「过 / 不过」，本目录只回答「现在多少」。
把两者混在一起的实际后果已经出现过一次——第一轮 `--cold` 全量构建要 114 s，如果它挂在门禁里，
每次提交都白等两分钟，而真正有用的数字会被 PASS 淹没。因此门禁的 `13-baseline` 仅在显式要求时调用。

## 2. 三个采集点与产物

| 采集点 | 入口 | 产物 | 判定 |
|---|---|---|---|
| 构建耗时 | `scripts/baseline.sh [--cold]` | `build-time.csv` | 不做判定（见 §5） |
| CLI 端到端延迟 | `crates/app-cli/tests/perf_baseline.rs` | `cli-latency.csv` | 中位数 ≤ 门槛，`cargo test` 内断言 |
| kernel 类型微基准 | `crates/kernel/tests/bench_types.rs` | `kernel-types.csv` | 仅量级哨兵（见 §4） |
| 内存链规模曲线 | `crates/analysis-memory/tests/resource_budget.rs` ＋ `crates/application/tests/memory_scale_baseline.rs` | `memory-scale.csv` | **比值哨兵，不做门禁判定**（口径与六条不可比声明见 §9） |

原始日志（含 cargo 自报耗时、脱敏前的真实路径）落 `raw/<UTC 时间戳>/`，每轮一个目录，只追加不覆盖。
RSS 双源校准行同样归档在 `raw/*/rss-calibration.log`，它是「资源探测不是假的」这条断言的证据。

### 2.1 P7 加入的第四类产物：诊断开销画像

| 采集点 | 入口 | 产物 | 判定 |
|---|---|---|---|
| 在线采集/诊断开销（POC-14 A~G 七臂） | `poc/poc-14-diag-safety` + `poc/poc-13-jvm-online/{run-arms,jfr-arms}.sh` | `P7-诊断开销画像.md`（原始样本落 `poc/reports/data/POC-14-*`） | **不做门禁判定**，只给参考值 |

与上面三项不同的是：它量的是**别的进程**（真 JVM）而不是本仓库代码，所以门槛一律写在
POC 侧而不是 `quality-gate.sh` 里，且按 JPA-09-004 §17.6 不得从它得到「某种诊断方式适合生产」的结论
（写死的限定语与未测清单见该件抬头与 §7）。

## 3. CLI 端到端判定口径

**口径：端到端延迟 ≤ 首轮实测中位数 × 1.3，且不小于下限 20 ms。** 门槛写成可执行的
`const fn budget(median, floor)`（`perf_baseline.rs`），不是手抄进文档的数字——改实测值即改门槛。

两轮实测（release，每场景 7 次取中位数，每次全新 tempdir）：

| 场景 | 样本（ms） | 中位 | 门槛 |
|---|---|---|---|
| `jpa --version --json` | 626, 4, 3, 3, 3, 4, 3 | 3 | 20 |
| `jpa doctor --json` | 4, 5, 5, 4, 4, 4, 4 | 4 | 20 |
| `jpa task submit --type demo --cpu-busy 150 --wait 30` | 36, 36, 35, 35, 44, 44, 34 | 36 | 46 |

两个必须写下来的细节：

- **首次采样 626 ms 是进程冷启动 + 页缓存缺失，不是性能缺陷**（其余 6 次全部 3~4 ms）。
  这正是加下限的实测依据：只按中位数 ×1.3 会得到 4 ms 的门槛，任何一次调度抖动都能把它打红。
- **失败样本不得计入基线**：`timed()` 先断言退出码 0 且 JSON `ok: true`，再记录耗时。
  否则「命令直接报错所以特别快」会被当成性能改进。

## 4. kernel 微基准判定口径与已知限制

22 条操作，每条一个**量级哨兵**（`sentinel_ns`，取首轮 release 实测上取整后放宽）。哨兵能拦住
「每次调用重新编译正则」「意外退化成 O(n) 扫描」这一量级的性能灾难，**拦不住 20% 级别的统计漂移**。

> **限制（必须如实登记）**：`criterion` 不在本机 cargo 缓存内（无网），因此**没有多次采样分布、
> 没有置信区间、没有反优化校验，本基线不具备统计回归判定能力**。这条差距已写入风险登记表，
> 补齐属 P3（引入统计框架后按 `JPA-08-006` §9 重定阈值）。

同一份代码连跑两轮（同为 release）的实测偏差，就是上面那句话的证据：
`id.uuid_v7_new` 995 → 1 169 ns（1.17×）、`error.construct_with_context` 716 → 910 ns（1.27×）、
`version.parse` 117 → 147 ns（1.26×）。**1.3× 以内的差异在这台机器上无法与噪声区分**，
所以门槛只用数量级；所有哨兵相对实测值留有 ≥3× 余量。

`debug` 与 `release` 分档记录在 `profile` 列，debug 档哨兵统一乘 `SENTRY_DEBUG_FACTOR = 40`
（实测两档差 2×~40×），否则会得到一个「debug 下必红、于是所有人忽略它」的测试。

## 5. 本轮实测发现（基线不是只为了存档）

**kernel 错误路径存在真实性能缺陷，已修复。** 首次采集时 `error.construct_with_context`
= 18 260 ns、`id.parse_invalid` = 22 093 ns——构造一个错误对象比生成一个 UUID v7 贵 18 倍。
定位到两处：

| 位置 | 问题 | 修复 | 结果 |
|---|---|---|---|
| `error.rs::is_forbidden_diagnostic_key` | 循环内对 12 个禁键逐个 `format!` 并重建压缩串 | 预计算常量表 + 一次后缀匹配（等价性已证明，另加守护单测防两表漂移） | — |
| `error.rs::mask_secret_assignments` | 每个字节位置整段 `to_ascii_lowercase()` → O(n²) | 逐字节 `eq_ignore_ascii_case` + 就地判断 `=`/`:` | — |

修后 release：**716 ns / 780 ns**（约 24×~27×），整个 bench 套件从 8.62 s 降到 1.12 s。
影响面不止错误处理——解析与采集的失败分支都会构造 `JpaError`。

同时新增三条**复杂度哨兵** `sanitize.len_256/1024/4096`，用同档内比值断言（4× 长度 ≤ 6× 耗时）
把 O(n²) 复发直接判红，因为它与 profile 无关，比绝对值可靠。实测 2 333 / 7 157 / 26 847 ns
≈ **6.6 ns/byte 线性**。

**P3 优化候选**：脱敏 6.6 ns/byte 意味着一条 4 KiB 的 Java 堆栈要 27 µs。若按每样本一条诊断计，
100 万样本会烧掉 27 s。P3 需要把脱敏挪出采样热路径（批量/惰性处理）。

## 6. 构建耗时：为什么不做判定

| 模式 | 首轮 | 次轮 | cargo 自报 | 重编单元 |
|---|---|---|---|---|
| `hot-noop`（无改动） | 18 s | **0 s** | 0.21 s | 11 → 0 |
| `hot-touched-kernel`（改底层 crate） | 12 s | **11 s** | 11.04 s | 9 |
| `cold-full`（空 target 全量） | **114 s** | 未采集 | 1m54s | 190 |

首轮 `hot-noop` 记到 18 s 是**测量污染**：当时刚改过 `kernel/src/error.rs`，target 是半失效状态，
11 个 crate 被重建。第二轮才是真实的无改动增量（0.21 s，`Fresh` 全命中）。

结论：这条指标的可复现性依赖「上一次构建的确切状态」，两次数相差 60× 而代码零改动。
**因此构建耗时只登记为参考值，不设门槛、不进门禁。** 增量构建的真实参考值是 ~11 s
（触碰 kernel 会连带重建全部下游 crate，这最接近日常开发循环里的一次「等编译」）。

## 7. RSS 双源校准（WP-P1-007）

`raw/*/rss-calibration.log` 的实测行：

```
[WP-P1-007 实测校准] 缓冲 128 MiB → RSS 增量 128 MiB / 计数增量 128 MiB / 增量偏差 1.00x / 页大小 16384
```

偏差 1.00× 说明 `/proc`-style 计数器与 `ru_maxrss` 在真实分配下互相印证，不是各报各的。
页大小 16 384 是 Apple Silicon 的 16 KiB 页——这决定了 RSS 增量的量化单位，也是阈值不能设太紧的原因。

## 8. 复现

```bash
scripts/baseline.sh                 # 热构建 + CLI + kernel + RSS + 内存链规模曲线（默认 --offline，输出绝对路径）
scripts/baseline.sh --cold          # 追加空 target 全量构建（本机 ~2 分钟）
scripts/baseline.sh --only kernel   # 只重跑微基准
scripts/baseline.sh --only mem      # 只重跑内存链规模曲线（D-90 补账，本轮新增）
```

**非 bash 环境（Windows 本机无 `bash`，登记 D-399）直接跑下面两条等价命令**——
它们与 `baseline.sh` 的 `mem` 步逐字一致，只是 `OUT_DIR` 要自己给绝对路径
（cargo 把集成测试二进制的 cwd 设成**包目录**，相对路径会让 CSV 落到 `crates/.../docs/` 里去）。
**在仓根执行**，让 `%CD%` 展开成仓根的绝对路径——本文故意不写死任何一台机器的盘符，
否则这份复现说明本身就成了一次路径入档（§9.3 的敏感件纪律）：

```bat
set JPA_PERF_MEASURE=1
set JPA_MEM_SCALE_CSV=%CD%\docs\reports\baseline\memory-scale.csv
set JPA_RUN_ID=<UTC 戳>-<git 短哈希>
cargo test --offline --release -p jpa-analysis-memory --test resource_budget -- --ignored --nocapture --test-threads=1
cargo test --offline --release -p jpa-application --test memory_scale_baseline -- --ignored --nocapture --test-threads=1
```

两个可选旋钮控制采证窗口（都不设 = 跑全档，与 `baseline.sh` 的 `mem` 步一致）：

| 旋钮 | 作用 | 未设时的行为 |
|---|---|---|
| `JPA_SCALE_TIERS` | 逗号清单，如 `synth-n1,synth-n2,synth-n3`；只跑被列出的合成档 | 全档（含 `synth-n3-wide` / `synth-n3-tall`） |
| `JPA_SCALE_TIER` | `=big` 才放开 `synth-n4` / `synth-n5` | 两档各落一行 `Skipped` |

它们的必要性是首轮实测测出来的：16 GiB 单机上 `synth-n3-wide`（8 边/节点）与
`synth-n3-tall`（root 扇出 98 900）的单档成本高于 `synth-n3` 本身，而阶梯最初把整批行
攒到循环结束才写 ⇒ 跑 48 分钟不交文件等于一无所获。现口径是**逐档落盘 + 逐档 `println!`
进度**，未选中的档落 `Skipped` 行而不是静默缺失——下一轮仍能区分「没跑」与「跑失败」。

判读一律走 `python scripts/dev/mem-scale-report.py`（只读 CSV，不写仓内文件；
`--out` 必须指仓外路径）。**禁止用 powershell 写判读件**——仓库既有判据件全是 `.py`/`.sh`。

退出码 1 同时覆盖「哨兵命中」与「判定表命中需人工确认」两类，**不能拿它当哨兵结论**；
要机读三哨兵是否 0 命中，看报告首段的「## 哨兵自证」表（S1/S2/S3 各一行 PASS/RED）。
本轮采证的 S1 命中 0 即从那里读，而不是从「脚本没报错」推。

两个测试都是 `#[ignore]`：**基线不能混进常规 `cargo test`**，否则 CI 每轮都要付 114 s 构建和秒级计时噪声，
而且抖动机器会让门禁变红。重定基线时给 `JPA_PERF_MEASURE=1`（只测不判）后人工确认数字再改门槛常量。
（那句话写于只有两个采集点时；到 §9 为止带 `#[ignore]` 的基线件已有四个测试目标，
门控口径相同：不设 `JPA_PERF_MEASURE=1` 就只跑冒烟。）

## 9. 内存链规模曲线：口径与六条不可比声明

采证件两份：`crates/analysis-memory/tests/resource_budget.rs`（合成阶梯，文件名照抄
`WP-P5-005` 的点名，销账可 grep）与 `crates/application/tests/memory_scale_baseline.rs`
（真实 HPROF 六段归因）。产物 `memory-scale.csv` 是一行一个
`(dataset, caliber, stage, tier)` 的 20 列宽表，**表头即 schema，一经首轮采证冻结**：
改列名 = 换基线，历史行随之不可比。

真实侧住 `application` 不是图省事，而是分层逼迫：`analysis-memory` 禁依赖 `parser-*`，
且 `architecture_guard.rs` 的 `deps_of(…, &["normal","dev","build"])` **连 dev-dependency 一起拦**。

用例名（与两份件里的 `fn` 逐字一致）：合成侧 `synthetic_smoke_n1_wiring`（不 ignore，只跑 N1 冒烟）、
`synthetic_scale_ladder_measured`、`budget_verdict_three_states_measured`、`parallel_shard_gain_probe`；
真实侧 `real_hprof_chain_is_wired`（不 ignore）、`gd_p10_h0_six_stage_attribution`、
`ext_hprof_six_stage_attribution`、`sensitive_sentinel_rejects_a_drive_letter`。

值域（越界即写入方与表头漂移，判读件直接报错退出）：

* `caliber` ∈ `build` / `build_compact` / `parse_memory` / `parse_stream` / `analyze_e2e` / `synth_probe`
* `verdict` ∈ `Measured` / `Skipped` / `Suspicious` / `Unavailable`（超预算三态不进 `verdict`，
  而进 `note` 的 `verdict=Accepted|Rejected|Degraded`，否则值域被污染）
* `os_rss_bytes` 在 Windows **留空**、`peak_source=counting_global_allocator`（事实：`procres.rs`
  在 Windows 直接返回 `unsupported_probe`）；`Skipped` 行的数值列一律**留空而不填 0**（D-288）

### 9.1 六条不可比声明

1. **本表不是门禁**。它只回答「现在多少」，不回答「过不过」；门禁 43 步 tally 与本步零耦合
   （`quality-gate.sh` 的 `13-baseline` 只在显式 `--baseline` 时调）。
2. **`Skipped` / `Unavailable` 行不计入任何求和**。判读件把它们单列一节输出，就是为了
   「这一档没数据」与「这一档没跑」在表里可区分。
3. **合成与真件禁止同 series 对比**（`caliber` 不同形），且**同一张求和表内禁止混 `caliber`**：
   `build` 行含 UUIDv7 构造成本、`build_compact` 行不含，两行相加的占比表没有物理含义。
   同理 `parse_pass2` 是派生量（`parse_total − parse_pass1`），**不参与求和**。
4. **Windows 峰值单源**（`CountingGlobalAllocator`），RSS 第二源不可得 ⇒ 双源校准顺延
   Linux/macOS 参考机（登记 D-400）。本节所有 `peak_bytes` 都是分配器口径，不是 OS 口径。
5. **拟合区间必须明示上下界，区间外禁止引用**。真实 20 M 节点档是否覆盖
   **取决于本机是否喂 `JPA_SCALE_HPROF`**；未覆盖则曲线主体全来自合成档，不得拿去支撑
   「真实千万对象堆的处理时间」这类结论（D-68 一族写法）。
6. **本表故意没有 `budget_ms` 列**——这是与 `cli-latency.csv` 的唯一结构差异，必须解释清楚：
   基线不产门槛，门槛要等曲线定档后另议。把 `budget_ms` 写进一张只有两轮采样的表，
   等于把噪声当承诺。

另有三条实现时才发现的口径差异，不写下来下一轮一定会被误读：

* **本层边数 ≠ census 边数（口径差，不是回归）**。`collect_records` 只落 `instance_field` 与
  `object_array` 两档边；GD-P10 h0 实测 133 736 vs `facts.tsv` 的 136 277，差额是
  `static_field`（1 494）+ `class_link`（1 047）。因此 facts 对账里**只有 `objects` 是逐数硬
  断言**；`edges` 只断「本层 ≤ census」，`unreachable` 只断「本层 ≥ census」（本层边集是其
  子集 ⇒ 不可达只能更多），两个差额均写进 `note` 由判读件披露。首跑时 `unreachable` 写的
  是 `assert_eq!`，当场判红——把一个口径差当成一次回归（登记 **D-407**）。
* **千万档不走 `graph::build`，且 `build` 零产品调用方**。`graph.rs:447-448` 的文档写着
  「产品路径必须走 `build`」，而内存链唯一产品入口 `memory_service.rs:148` 调的是
  `build_compact`（登记 D-403，含这处文档与现状的矛盾）。
* **空跑底线随节点数缩放**。计划草案写的是统一 `MIN_COMPARABLE_BYTES`（4 MiB），而紧凑
  布局的真实成本只有 ≈67 B/节点 ⇒ 5 万节点的 N1 实测活量 3.35 MB，固定底线会把最小档
  误判为空跑。现口径是 `vacuous_floor(nodes) = max(nodes × 8 B, 64 KiB)`，
  **1 M 以上档仍然要过 `MIN_COMPARABLE_BYTES`**——底线没被放松，只是不再对最小档失真。

### 9.2 瓶颈判定表（与 `scripts/dev/mem-scale-report.py` 的 `RULES` 常量逐字一致）

两处必须同步改：脚本里的常量是执行体，本表是给人读的那一份。

| 条件 | 结论 | 下一步杠杆 |
|---|---|---|
| `exponent` ∈ [0.85,1.15] ∧ `share` ≥ 0.20 ∧ `gain@4` ≥ 2.5 | 近线性且切得动 | **接 D-57/D-58**：该 stage 挂 `SchedulerClass::Cpu` |
| `exponent` ∈ [0.85,1.15] ∧ `gain@4` < 1.5 ∧ `bytes_per_node` > 100 | 访存带宽/延迟主导 | 先改布局（D-394 那类 CSR 化），并行会加剧核间争抢 |
| `parse_pass2 / parse_pass1` ≥ 0.6 | 第二遍复用是主要成本 | 优先「单次展开+布局缓存」或 `descriptor.parallel` 分片解析，而不是给下游提速 |
| `analyze_e2e / Σ stage` ≥ 1.4 | 有非流水线开销 | 先摘 `bytes.clone()`（`memory_service.rs:136`），比任何并行都便宜 |
| `stage` 以 `paths_` 开头 | **不参与决策** | 13 号事实：无产品调用方，只登记 **D-402** |
| `dominator` exponent ∈ [1.0,1.2] ∧ `gain@4` < 1.5 | LT 内禀串行（pointer-chasing） | 转磁盘驻留（JPA-07-008 §5.7）或 Semi-NCA 换算法评估，**不接并行** |

**表里 `gain@4` 的取值口径（不进表格，否则与脚本 `RULES` 逐字对账失败）**：第 1/2/6 条的
`gain@4` 取的是**按边数归一后的 `gain-adj@4`**——分片按 objId 区间切时会整片丢弃跨片边
（K=4 只得到 77.6% 的边），naive `gain` 把「少干活」当成「跑得快」而**偏高**（**D-406**）。
判读件表 3 同时输出 naive 与归一两列，**判定只用后者**；脚本里 `RULES` 常量旁的注释与本段
同口径，两处也得同步改。

### 9.3 外部件与敏感件纪律

`JPA_SCALE_HPROF` 指向的本机大 dump（生产件，含客户机构名）只在显式设置时才跑，
输出**只有** `dataset_id=ext-<sha256 前 16 位>` 与尺寸；路径不进 CSV、不进日志、不进本报告
（`raw/` 是 git 跟踪目录）。判读件的 S1 哨兵只扫 `memory-scale.csv` 与
`raw/*/memory-scale.log`，机构名/用户名 needle 走 `JPA_SENSITIVE_NEEDLES` 从 env 传入
（**不把客户名硬编码进判据件**——那本身就是一次泄露）。

### 9.4 补采的披露义务

权威轮之后若单独补跑 `--only mem`（或 §8 的那两条等价命令），产出的行会**追加进同一张
`memory-scale.csv`**（`csv_path()` 的缺省就是该文件，写入是只追加语义）。三条纪律：

1. 补跑行必须带自己的 `run_id`。缺 `JPA_RUN_ID` 时测试侧落 `<UTC 戳>-manual`——**这个后缀就是
   补跑标记**，不得手填成权威轮的 id 冒充同轮；
2. 补跑的墙钟时刻与原因要写进本节或对应报告（形如「本轮补采时间戳 `2026…Z`，原因…」）。
   归档后补跑会让本 CSV 的 mtime 晚于 `index.md`，没有这行说明，读者只能拿 mtime 猜（D-288
   同族的「静默差异」）；本件自己的实测就是一次反面教材：补采行一度被会话遗留的
   `JPA_MEM_SCALE_CSV` 写进了仓外旧轮文件（**PD-138**），当时的日志一个字都没提落点；
3. 非独占机器上补跑的行**不得与权威轮同表求和**（§9 第 ⑤ 条的独占前提）：要么单列一节，
   要么整批作废。

**本轮发生了一次补采**（下面四条即第 1/2 条纪律的履行）：

- 时刻与身份：UTC `20261213T064308Z`（本地 14:43:08），`JPA_RUN_ID=20261213T064308Z-1a5243e-suppl`。
  它是**显式传入**的而不是缺省的 `-manual` ⇒ `-suppl` 后缀就是本轮补采标记，与权威轮可机读区分；
- 原因：权威轮把 `synth-n3-wide` / `synth-n3-tall` 落成了 `Skipped`，结构维度（边密度 / root 密度）
  没有实测点；且入表的探针/三态行全为 PD-132/134/135 修复前产物（无 `NODES-ONLY` / `gain-adj@K` /
  `tri-state=1` 令牌）；
- 独占性：补采机同一台、同样独占（期间未跑其他重负载），三个 `#[ignore]` 用例单进程
  `--test-threads=1` 跑完三态 + 探针，阶梯跑到 `synth-n3-wide` 的 `paths` 段：该段连续约 27 分钟
  未产出（整进程 29 分 28 秒时终止）⇒ 按 **PD-133** 主动终止（进程 CPU 累计与墙钟相等，是满载不是在等）；
- 行数与口径：权威表由 **74 行 → 90 行**（+16：三态 3 / 探针 4 / `Skipped` 3 / wide 六段），
  `run_id` 三个值。补采行**只用于 §3-bis 的跨进程量级对照**（P10）：与权威轮同轴求和的只有
  `live_delta_bytes` 类字节量，绝对 ms 不入任何求和面（第 ⑤ 条）。
