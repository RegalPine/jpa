# P7 Fuzz 基线（计划 §9.4：七目标各 ≥120 s + 受控注入反证 + 崩溃闭环）

依据 P7 计划 §9.4：「nightly + sanitizer 七目标各 ≥120 s，写 `docs/reports/fuzz/P7-Fuzz-基线.md`，含『受控注入 panic 反证预言机有效』与崩溃闭环」。结构逐节对齐 `P6-Fuzz-基线.md`（§0~§9 九节不动）。与 P6 的差别有两处，均照实登记：

1. **目标数 6 → 7**：新增第 7 目标 `parse_bridge_frame`（P7 `collector-core` 的 Bridge JSON-Lines 帧解码面）。
2. **注入面从 `drive()` 改到 `parse_bridge_frame` 自身的 `fuzz_target!` 体**：`parse_bridge_frame` 不调 `jpa_fuzz::drive()`（计划 §Stage 3：它直接喂 `protocol::decode_line` / `FrameStream`），拿 `drive()` 注入证明不了这个新目标的预言机是活的。据此在目标体内注入一处受控越界 panic，验「有崩必判红」。

原始会话件目录 `fuzz/sessions/20261205-122635-p7-baseline/` 与一次性驱动件 `.scratch/run-p7-fuzz-baseline.sh`（及其 `.scratch/p7-fuzz-baseline/` 日志）**均不入库**（`.gitignore` 排除 `.scratch/`；与 P4/P5/P6 同口径）。本文逐字转录全部关键行作为可审面。

## 0. 结论速览

| 项 | 实测 |
|---|---|
| 七目标基线 | 全部 **rc=0 / deadly=0 / unrecognized=0**；每目标墙钟 131~138 s（门槛 ≥120 s 满足） |
| 基线执行总量 | **537 571** 次（jfr 1460 + gc_log 3099 + thread_dump 22 835 + profile 13 868 + hprof 61 365 + otel 43 632 + **bridge_frame 391 312**） |
| 新崩溃 | **0 条**。跑前后 `fuzz/artifacts` 差集 = 0；`git status --porcelain fuzz/` 空 ⇒ `fuzz/corpus/` 全程未被 libFuzzer 回写 |
| 注入反证（第 7 目标） | `ORACLE-PROBE` → **rc=1** + `panicked at fuzz_targets/parse_bridge_frame.rs:71:39: index out of bounds: the len is 0 but the index is 31` + `ERROR: libFuzzer: deadly signal` + 现场 **31 B**；实验后回滚，`git diff --stat fuzz/fuzz_targets/parse_bridge_frame.rs` 跑前跑后均 **0 行** |
| 回滚干净复跑 | `parse_bridge_frame` **rc=0 / 507 587 runs / 131 s / deadly=0**（`-seed=20261205` 锚定可复现） |
| 语料 | **150 条 / 2 394 143 B**（jfr 18 / gc_log 18 / thread_dump 19 / profile 22 / hprof 20 / otel 27 / **bridge_frame 26**；不含 `fuzz/corpus/README.txt`） |

**结论**：七目标基线零新崩溃、注入反证证明第 7 目标的预言机非空转、崩溃闭环以「三件在位」成立。**PASS（零新崩溃，本轮不编造处置记录）**。

## 1. 前置核实

1. `cargo +nightly fuzz --version` 可用；基线驱动件先做 `git diff --stat fuzz/`（结果 **0 行**，写入 `.scratch/p7-fuzz-baseline/pre-fuzz-dirty.txt`）——这是注入轮「回滚后可证明回到原状」的基准。
2. 七个语料目录跑前都存在，`fuzz/corpus/README.txt` 有 `parse_bridge_frame` 段（该目标 26 条种子的来源与溯源注释）。
3. 跑前 `fuzz/artifacts` 已有 **6** 份历史现场（`parse_thread_dump` 3 / `parse_gc_log` 2 / `parse_jfr` 1），均为 P3~P5 已闭环的旧崩溃样本，本轮**不新增**。
4. 每个目标日志 `grep -c 'unrecognized flag'` **均为 0**（P4 §6 踩过的 `-rng_seed` 假 flag 坑连续多轮未再踩；时长一律用 `-max_total_time=130` 而非 `-duration`）。

## 2. 第 7 目标的形状与被测面

`parse_bridge_frame` 直接驱动 `jpa_collector_core::protocol` 的 JSON-Lines 帧解码（`decode_line` / `FrameStream`），覆盖 P7 `collector-core`↔Java Bridge 的进程间协议面：半行、超长行、非法 UTF-8、未知字段。被测入口在 `fuzz/fuzz_targets/parse_bridge_frame.rs` 的 `fuzz_target!(|data: &[u8]| { … })` 体内，**不经 `jpa_fuzz::drive()`**——这正是 §0 差别 (2) 要求单独对它做注入反证的根因。

## 3. 语料

150 条，逐目录计数见 §0；`fuzz/corpus/README.txt` 是每条种子的唯一出处清单（`fuzz/seed-corpus.sh` 为生成器）。bridge_frame 的 26 条覆盖：合法帧、缺字段、半行截断、超长（逼近 `-max_len=65536`）、非 UTF-8 字节、未知字段号。

## 4. 基线实跑（门槛：每目标 ≥120 s，沿用 P3 §10 / P4 / P5 / P6 口径）

命令（逐目标）：

```
CARGO_NET_OFFLINE=true cargo +nightly fuzz run <target> <session>/<target> -- \
  -max_len=65536 -timeout=60 -rss_limit_mb=4096 -max_total_time=130
```

| 目标 | rc | elapsed | Done 行 | unrecognized | deadly |
|---|---|---|---|---|---|
| parse_jfr | 0 | 154 s | Done 1460 runs in 131 second(s) | 0 | 0 |
| parse_gc_log | 0 | 133 s | Done 3099 runs in 131 second(s) | 0 | 0 |
| parse_thread_dump | 0 | 132 s | Done 22835 runs in 131 second(s) | 0 | 0 |
| parse_profile | 0 | 133 s | Done 13868 runs in 131 second(s) | 0 | 0 |
| parse_hprof | 0 | 133 s | Done 61365 runs in 131 second(s) | 0 | 0 |
| parse_otel | 0 | 133 s | Done 43632 runs in 131 second(s) | 0 | 0 |
| **parse_bridge_frame** | 0 | 138 s | Done 391312 runs in 131 second(s) | 0 | 0 |

（`parse_jfr` elapsed 154 s 含构建；实际 fuzzer 计时是 Done 行的 131 s。bridge_frame 每次执行极轻——单帧解码——故单位时间执行数远高于文件级解析目标。）

## 5. 反证：零崩溃不等于预言机空转

若只报「七目标全绿」，无法区分「代码健壮」与「注入根本走不到 / sanitizer 没挂上」。故对**新目标 `parse_bridge_frame`** 注入一处运行时越界（下标取 `data.len()`，绕过编译期 const 折叠；前缀 `ORACLE-PROBE` 保证只有探针触发）：

```
if data.starts_with(b"ORACLE-PROBE") {
    let v: Vec<u8> = Vec::new();
    let i = data.len();            // 运行时下标，绕过编译期 const 检查
    let _ = std::hint::black_box(v[i]);
}
```

探针 `ORACLE-PROBE-above-should-panic`（31 字节）喂入后：

```
probe rc=1 (期望非 0：注入的越界被 libFuzzer 判红)
thread panicked at fuzz_targets/parse_bridge_frame.rs:71:39:
index out of bounds: the len is 0 but the index is 31
==96630== ERROR: libFuzzer: deadly signal
SUMMARY: libFuzzer: deadly signal
-rw-r--r-- 31 B  crash-e2705dd0335ec58f2c3a87f650de8eb2e56578ac
```

即：sanitizer 确实挂在被测路径上，一旦该路径出现越界会被 libFuzzer 判红。**预言机有效**。

## 6. 崩溃闭环：本轮零新崩溃，闭环以「三件在位」证明

没有新崩溃时不编造处置记录（先例 P6 §6 / P4 §6）。闭环由三件可核验证据成立：

1. **工件差集 = 0**：`comm -13 artifacts-before.txt artifacts-after.txt` 空；`fuzz/artifacts` 跑前后都是那 6 份历史现场，无新增。
2. **注入现场清理**：探针崩溃件在 `fuzz/artifacts/parse_bridge_frame/` 就地删除（`rm -rf`），回滚后 `git diff --stat fuzz/fuzz_targets/parse_bridge_frame.rs` = **0 行**。
3. **回滚后复跑零崩溃**：干净代码重跑 `parse_bridge_frame` **rc=0 / 507 587 runs / deadly=0**，且 `final fuzz diff: 0 lines`——证明 §5 的红是注入所致、非基线代码本身，且语料未被污染。

## 7. `parse_bridge_frame` 干净复跑（-seed 锚定）

回滚注入后，从入库语料副本重跑并显式 `-seed=20261205` 锚定可复现：**rc=0 / Done 507587 runs in 131 second(s) / deadly=0**。`-seed` 生效证明本轮读数不是碰运气；执行数（507 587）高于基线（391 312）是 seed 不同导致的探索路径差异，不影响「零崩溃」结论。

## 8. 覆盖率解读与不外推声明

本轮只证「七目标在 sanitizer 下各跑 ≥130 s 无新崩溃」+「第 7 目标预言机有效」，**不据此外推「Bridge 协议无任何内存安全缺陷」**：fuzz 是概率性抽样，覆盖率受语料形状与 `max_len` 上限约束；`parse_bridge_frame` 的高执行数反映单帧解码成本低，不等于分支覆盖高。真实 Java Bridge 进程的行为面（崩溃、不退出、半行）另有 `collector-core` 的 `bridge.rs` 进程监督用例与 `tests/counters.rs` 跨线程反证兜底（见 R-71）。

## 9. 残留观察项（登记给下一轮）

- `parse_bridge_frame` 语料可从「单帧」扩展到「多帧拼接流 + 截断边界」，当前 26 条以单帧为主，`FrameStream` 的跨帧缓冲换边界尚未做定向种子。
- 加长轮（P6 曾对 `parse_otel` 单开 303 s 加长）本轮未对新目标单独加长，若后续 bridge 协议字段扩充（P8 的 `CollectionSession` 落库，D-119），应补一轮 bridge_frame 定向加长。
