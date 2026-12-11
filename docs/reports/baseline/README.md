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
scripts/baseline.sh                 # 热构建 + CLI + kernel + RSS（默认 --offline，输出绝对路径）
scripts/baseline.sh --cold          # 追加空 target 全量构建（本机 ~2 分钟）
scripts/baseline.sh --only kernel   # 只重跑微基准
```

两个测试都是 `#[ignore]`：**基线不能混进常规 `cargo test`**，否则 CI 每轮都要付 114 s 构建和秒级计时噪声，
而且抖动机器会让门禁变红。重定基线时给 `JPA_PERF_MEASURE=1`（只测不判）后人工确认数字再改门槛常量。
